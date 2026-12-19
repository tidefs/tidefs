# xfstests observation models

This directory models selected operations and observations from the pinned
xfstests corpus. The inventory identifies each mapped row and its model. A
mapping does not cover all filesystem behavior in that row. `RowRun.v`
checks which single upstream attempt a guest can credit.

## Whole-suite inventory

Run `python3 proofs/xfstests/inventory.py /path/to/clean/xfstests` to emit a
row-by-row TSV. Use the clean `v2023.05.14` upstream Git checkout at
`33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce`. This is the source version of the
`xfstests` package in TideFS's locked `nixpkgs`; `flake.nix` applies the
TideFS observation patches. Regenerating the upstream group lists after
applying those patches and the extra `generic/245` patch produced the
same row identities and group tags. The standalone
`validation/xfstests_git_rev.txt` is not read by these Nix guest lanes.

The inventory uses upstream `tools/mkgroupfile`, not the number of files
under `tests`. At this pin it finds **1,890 registered rows**, including
**727 generic** and **3 shared**. For FUSE (`FSTYP=fuse`) and K7 native
(`FSTYP=tidefs`), the static gate results are the same:

| Rows | Meaning |
| ---: | --- |
| 541 | Generic/shared group with a literal filesystem gate admitting this type, subject to runtime requirements |
| 186 | Generic/shared group whose filesystem gate was not resolved statically |
| 3 | Shared rows whose literal gate excludes both TideFS types |
| 1,153 | Separate filesystem group, outside normal generic/shared selection |
| 6 | Upstream runner self-tests |
| 1 | Separate performance profile |

A separate group is not an unsupported verdict. Direct `_require_*` calls
are leads for checking prerequisites, not an exhaustive list: common helpers,
branches, tools, mount options and scratch devices affect admission. The two
currently selected rows `generic/008` and `009` have no literal filesystem
gate and are reported as unresolved; this does not change their guest
selection. `kmod-xfstests-smoke` tests two internal authority/mount labels,
not upstream rows.

`fuse_scoreboard_exclusion_listed` records literal membership in
[`scripts/tidefs-xfstests-exclude`](../../scripts/tidefs-xfstests-exclude).
The FUSE scoreboard wrapper supplies this file by default; neither VM
guest uses it to select its default requests. For example, `generic/009`
is requested by both guests and listed in the scoreboard exclusion file.
Of the 1,890 registered rows, 75 are listed. The inventory rejects an
unregistered entry or a nonliteral pattern instead of silently reporting
an incomplete list. This column does not resolve custom exclude files or
runner options, predict a skip, or record a pass.

The prerequisite-gap columns report known carrier limitations for direct,
unindented calls: ordinary FUSE does not provide FIEMAP, collapse range or
insert range. Its scratch device is a FUSE mount label, not a block device
on which the pinned `_init_flakey` can drop writes, and it cannot satisfy
`_require_local_device $SCRATCH_DEV` or `_require_block_device $SCRATCH_DEV`.
Ordinary FUSE also cannot satisfy `_require_freeze`, the whiteout rename
probe, or the immutable/append-only flag probe. The pinned `_scratch_mkfs_sized` has
no branch for `fuse` or `tidefs`. The pinned `_require_logstate` helper
also does not admit either type. The `godown -f` shutdown probe returns
`EOPNOTSUPP` on both tested FUSE profiles. Native K7 intentionally does not
register `super_operations.shutdown` until it can quiesce the engine and
refuse new work; this is a source-level gap, not a mounted K7 result. These columns do
not change the literal gate or row selection, say which prerequisite the
runner will reach first, or imply support if no gap is listed. Indirect,
conditional and argument-dependent requirements need separate checks.

The TSV maps **80 rows to partial models** and leaves **1,810 unmapped**.
An observation mapping is not full syscall coverage. `RowRun.v` covers the
separate result-accounting contract and does not model filesystem behavior
for the other rows. Prove operation families once where the contract really
is shared, then connect each row's observed success, refusal and recovery
conditions to the relevant properties. Keep mounted evidence separate for
each carrier and do not infer it from static admission.

## Access ACL count: generic/026

`AclCount.v` models replacing one structurally valid access ACL. At or
below the configured limit the whole candidate is selected. An oversized
candidate leaves the exact previous entries selected, not just the same
entry count. Permission checks, ACL shape, and error codes are outside the
model.

The pinned row tries one below its filesystem-specific limit, the limit,
one above, and then 16 and 17 entries. Its helper defines no limit for
`fuse` or `tidefs`, so the unmodified row skips. The local VFS companion
uses TideFS's 32-entry limit and compares exact xattr bytes across the
same sequence, including reopen after refusal. It does not change the
upstream gate or qualify either mounted carrier.

## Working-directory stability: generic/028

The pinned row checks the path returned by `getcwd` while a child renames a
regular file in that directory. The helper does not require the child's
renames to succeed. `CwdStable.v` checks a stronger finite observation:
each round must contain an exact path and a successful child-rename receipt.
It proves that an accepted trace makes progress, every observed path equals
the original path, and the final occupied name follows the parity of the
successful moves. The model assumes no actor renames the working directory
or any ancestor, and does not prove syscall overlap or scheduling fairness.

The extracted companion releases one child rename per round and checks
`getcwd` before consuming that rename's success reply. It accepts either
ordering of the underlying syscalls. It also checks the moved child's exact
identity, bytes, and final name. It rejects missing receipts, zero rounds,
wrong paths, and an incorrect final name. On strict FUSE at `63bf9a7`, the
unmodified pinned row passed without skips; a separate fresh mount passed
129 companion rounds and exported cleanly. Native K7 remains unverified.

## Mapped writes and truncate: generic/029 and generic/030

Each row observes three histories before and after a clean scratch remount.
The model tracks logical EOF and the mapped length separately: remapping
leaves file bytes unchanged, shrinking does not shorten the mapping, and
growth cannot expose discarded bytes. An admitted mapped write changes only
its range without changing EOF. The model rejects a write that exceeds
EOF or the mapping, rather than predicting page-rounded access or a signal.

The proof gate runs positive and negative controls for the extracted
model. To check the pin itself, run `python3 test_mmap_image.py ORACLE
--pinned-suite CHECKOUT` with `ORACLE` built from `mmap_image.ml` and
`check_mmap_image.ml` (`check.sh` shows the build). The parser reads the
three `xfs_io` histories in each pinned script and expands the twelve
pinned hexdumps to compare every byte and EOF with the model.

On installed FUSE at `63bf9a7` with `--coherency writeback` (the guest's
configured profile), those exact `xfs_io` histories matched all twelve
images on a private file-backed Pool. Each remount used a clean export
and a fresh owner. A strict-profile probe returned `ENODEV` on the first
shared mapping; that profile uses direct I/O. These are companion runs,
not full upstream scratch-harness passes. Crash recovery and native K7
are unqualified by this result.

## Byte-range histories: generic/031 and generic/033

`ByteRanges.v` proves how an admitted collapse relocates each byte and
how keep-size zero changes only the union of the requested ranges, without
extending EOF. The model covers logical byte images, not alignment checks,
physical allocation or delayed-allocation reservations. A separate refusal
control compares the old image, not the successful collapse image.

`python3 -B test_byte_ranges.py ORACLE --pinned-suite CHECKOUT` compares the
four operations of `031` and the 17 operations of `033` with all three
pinned hexdumps. Build `ORACLE` as `check.sh` does. For `033`, the exact
schedule on strict and writeback FUSE at `63bf9a7` retained 65,536 bytes
and read back all zeros after clean export and fresh import. A separate
replay matched all 17 intermediate byte images in each profile.

On the same mounts, both `031` collapses returned `EOPNOTSUPP`, even
though the reported 4 KiB allocation unit met the row's congruency gate.
The refusal companion checked exact unchanged bytes and EOF around each
call and after clean reopen. Neither result is a full scratch-harness
pass or evidence of crash recovery. Native K7 remains unqualified.

## Directory replay and held rename targets: generic/034 and generic/035

`DirRecovery.v` models replay of additions to one previously persisted
directory. Applying a log twice does not accumulate a duplicate binding.
After the sync receipt, the prior and newly synced names must both survive;
after removing both names, the directory is empty and removable. The
model does not describe the on-disk log or classify arbitrary crash cuts.

A companion on strict and writeback FUSE at `63bf9a7` first checked the
persisted `foo` with a fresh owner. After creating `bar`, it waited for
directory and file `fsync`, then killed that owner before closing either
handle. A fresh owner recovered both exact identities and byte strings.
`rmdir` refused while either name remained and succeeded once both were
unlinked. This is owner-loss evidence, not the pinned device-mapper
write-drop test, a power cut, or native K7 conformance.

For `035`, `Rename.v` checks that the target of an overwrite has no links
in the fixture while the destination now names the source inode. The
unmodified pinned test passed on strict FUSE at `63bf9a7`. On strict and
writeback FUSE a companion also checked the new destination inode and the
original identity on each held descriptor (regular file and empty
directory), plus distinct old and new regular-file contents. This does
not cover additional hard links or concurrent namespace changes.

## Concurrent xattr replacement: generic/037

The row accepts either complete value, `foobar` or `rabbit_hole`, in each
of 1,000 observations. `Xattr.v` proves that admitted replacements with
those values leave the key continuously present in the abstract table. The
extracted checker rejects missing, truncated, and extra observations.
It does not infer a linearization order from sampled syscalls.

A companion on strict and writeback FUSE at `63bf9a7` used the pinned key
and both values. Each profile returned both values across 1,000 exact
gets. Each get was followed by an exact one-key list, and the writer
acknowledged replacements during each read batch. The regular-file
payload was unchanged. This is not a full scratch-harness run.

## Hard-link deletion replay: generic/039

`DirRecovery.v` distinguishes a logged deletion from an absent log entry.
Applying the deletion twice does not decrement the reconstructed link
count twice. `Links.v` checks the same two-name to one-name transition;
replaying no deletion would instead leave a name blocking removal.

On strict and writeback FUSE at `63bf9a7`, a companion first reopened and
verified both durable aliases. It removed `bar`, synced only the surviving
file `foo`, and killed the owner before closing that file handle. Recovery
retained only `foo`, with the original inode, exact payload, and one link.
`rmdir` refused before removing `foo`; both empty parent directories were
then removable. This is not the pinned device-mapper write drop or a
power-cut result. Neither row has native K7 conformance evidence.

## Replay of many hard links: generic/040 and generic/041

`AliasReplay.v` models one inode with many names. The last logged edit
for a name controls whether it survives, and applying the whole log
again does not change any name. The oracle checks every distinct name,
its inode and its reported link count, rather than checking only the
primary name's count. The model does not describe the on-disk format or
cover names pointing at different inodes.

Companions on strict and writeback FUSE at `63bf9a7` verified 3,001
baseline names before applying the pinned edits. They synced only the
original file, then killed the owner while its descriptor was still
open. Fresh owners recovered exactly 3,002 names in `040` and 3,003 in
`041`, all pointing to the original inode; `041` kept the reused name
and omitted the deleted one. Removing every alias left one link and the
original exact bytes. This is owner-loss evidence, not the pinned
device-mapper write drop, a power cut, or native K7 conformance.

## Recovered ranges and dense files: generic/042 through generic/045

`CrashRanges.v` separates byte provenance, logical size, and extent
coverage. For `042`, a recovered byte in the bounded cut model is either
an initialized zero or a byte from the file's logical image. Rocq proves
that neither choice exposes the old storage's `0xcd` marker. A successful
keep-size reservation preserves all 65,536 bytes; punch and keep-size zero
clear only the last 4,096 bytes and preserve EOF. The extracted checker
also rejects foreign bytes directly. The pinned row instead pipes `od -tx1`
through a case-sensitive `grep "CD"`; the control's `od` prints `cd`, so
that filter is not a reliable sentinel detector.

For `043` through `045`, the pinned rows permit missing and empty files.
They require each retained nonempty file to have an extent and no holes;
they do not compare its bytes or demand the final size. The model checks
positive, contiguous non-hole spans covering the entire observed nonzero
size, and rejects missing spans, holes, and truncated reports. In a separate
acknowledged case, Rocq proves that the byte oracle accepts only the full
expected `0xff` image at the required size. These checks do not model
journal encoding, allocator reuse, or `_check_scratch_fs`.

Mounted owner-loss companions on TideFS `63bf9a7`:

- `042`: strict and writeback FUSE wrote, read, and deleted a separate
  synced `0xcd` file, then exercised the pinned write and range operation
  against a synced sparse target. All six no-new-sync cuts recovered
  65,536 bytes containing only zeros or the write pattern. Acknowledged
  companions recovered the same inode, exact bytes and EOF after file
  and directory `fsync`. This does not establish physical block reuse.
- `043` through `045`: writeback FUSE recovered all 999 files per row after
  file and directory `fsync` and owner kill, with the original inode, exact
  `0xff` bytes and EOF (64 KiB, 64 KiB and 32 KiB). `SEEK_DATA` returned zero
  and `SEEK_HOLE` returned EOF on each file; these are not FIEMAP results.
  The 512 MiB trial hit `ENOSPC` before the cut. The 2 GiB repeat used a
  90-second mount deadline because the 15-second trial expired during import.

These companions do not substitute for the pinned forced shutdown, `042`'s
nested scratch format, `043`–`045`'s filesystem checker or no-new-sync
schedule, a power cut, or native K7.

## Sparse growth and durable sync: generic/046 through generic/049

`046` allows absent or empty files and requires at least one reported
non-hole extent for each nonempty file. A sparse tail is not a failure.
`047`–`049` instead require every name, the prescribed EOF, and at least
one extent. Those rows do not check exact bytes or forbid holes. The
`SyncRecovery.v` extent checker requires a complete logical map and
rejects missing data evidence for nonempty files.

The byte model proves that growing a written file preserves its prefix
and initializes the new tail to zero. The receipt model starts from an
already durable parent and an immutable batch. A successful file receipt
covers its own file; successful filesystem-wide persistence covers the
batch. A kernel return of zero without delivery to the owner does not
establish a filesystem-wide persistence receipt. This model does not
constrain which unsynced names the implementation may persist separately.

Writeback FUSE companions at `63bf9a7` on Linux `7.0.0-44-generic`:

- `046`: all 999 files retained their exact synced 32 KiB prefix after
  unacknowledged growth and owner loss. After acknowledged growth, all
  recovered at 64 KiB with a zero tail. `SEEK_HOLE` reported EOF, not the
  start of the zero tail; the byte result does not establish a physical hole.
- `047`: syncing each file, without syncing the parent, preserved all 999
  names, inode identities, and exact 32 KiB images after owner loss.
- `048` and `049`: `syncfs` returned zero without sending opcode 50. A
  separate trace control captured opcode 20 for `fsync`. The fresh mounts
  contained none of the 12 tested 10 MiB files or the 999 tested 32 KiB files.
  Explicit file and directory `fsync` preserved all names, identities and
  bytes in separate controls. These controls do not qualify `syncfs`.

The mount now requests the sync capability only when Linux supplies a
complete extended INIT offer. The Rocq model also distinguishes that offer
and the kernel's sync request from an actual successful barrier. On Linux
`7.4.0-070400rc6-generic`, the patched mount received opcode 50 for `syncfs`
on strict and writeback FUSE, and for global `sync` called by an unprivileged
process. After killing the owner, fresh mounts recovered every name, inode
identity, byte and EOF: 12 files of 10 MiB on writeback, 32 files of 32 KiB
on strict, and 999 files of 32 KiB on writeback. The old binary on the
same kernel and the patched binary on Linux `7.0.0-44-generic` did not
receive opcode 50 or recover the unsynced names.

The full `048` batch, pinned shutdown, FIEMAP, filesystem checker, power
cut, and native K7 remain unverified. See the [FUSE capability matrix](../../docs/FUSE_BINDING_STRATEGY_AND_FEATURE_MATRIX_P1-05.md#3-opcode-coverage-matrix)
for the mount-wide sync qualification requirement.

## Metadata and ACL recovery: generic/050 through generic/055

`MetadataRecovery.v` distinguishes read-only presentation from writable
backing media for the journaled, non-quota case of `050`. It proves that
a protected member requiring replay must refuse a replaying mount, an
explicit skip exposes an unreplayed read-only view, and writable media
allow replay behind a read-only mount. TideFS `--read-only` skips writable
journal recovery. It does not expose the separate replay-then-read-only
mode from the pinned test. The model does not cover the no-journal and
XFS quota variants.

The extracted checks cover the observable namespace and ACLs for `051`
through `055`: recovered cleanup leaves no entries, `00` through `99`
appear exactly, all eight ACLs match the pinned owner/group/mask/other and
named-user/group entries, and a complete recursive listing is preserved.
The ACL checker rejects two matching but wrong images; the listing
checker does not accept an incomplete scan. The model does not describe
journal sectors, repair algorithms, XFS log parameters, or quota replay.

On the `acb808a` build, strict and writeback FUSE both recovered the same
100 empty files with their inode IDs intact after owner loss, for batched
and per-create file `fsync` schedules with a directory `fsync`. Both also
recovered all eight mounted ACLs after file and directory `fsync` and owner
loss. The ACLs were unchanged after live `pool scrub`, which scanned no
data blocks on these empty files and did not repair anything. A bounded
pinned-`fsstress` companion used 500 operations per worker (four workers)
and recovered the complete 96-entry tree after explicit barriers. After
removing the tree, another reopen found an empty root. The read-only
companion mounted a write-protected loop member with `--read-only`: it
returned `EROFS` on creation, exposed only the acknowledged file, and
left the member byte-for-byte unchanged through export. The writable
reopen accepted another file.

These are owner-loss companions, not passes of `050`–`055`. They do not
qualify the forced shutdown, pinned log-state/repair checks, replay with
read-only presentation, power loss, or native K7.


## Extended attributes: generic/020 and generic/486

The row exercises the `user.*` namespace: empty and missing queries,
insert, replace, remove, a batch of numbered attributes, one long binary
value, and refusals for an overlong name. The batch count and long value
size come from the row's filesystem profile. At this pin, ordinary FUSE
asks for 1,000 numbered names and a 65,536-byte value. For `FSTYP=tidefs`
the fallback uses the reported block size divided by 40 and the reported
block size minus 256 bytes, respectively; the native result is unverified.

`Xattr.v` proves that successful edits change only the requested binding,
refused edits leave the table unchanged, and removing a batch clears exactly
its selected keys without dropping unrelated keys. The model's listing is
exact over its known keys. It represents the live bindings on one regular
inode and treats capacity admission as an input; it does not prove that the
carrier can admit any particular count or size, or that a value persists.

The Linux companion reads complete name lists and compares every `user.*`
value against the extracted model on a held descriptor. It checks all batch
values, not just the count, and rechecks the table after each invalid-name
refusal. It uses direct syscalls, so the overlong name returns `ERANGE`;
the upstream `attr` command reports `Invalid argument` in its output. The
normal Linux proof gate uses a small control profile, not a capacity test.

On strict FUSE at `c6debc5`, the pinned row passed without skips. A separate
fresh mount matched the companion at the full FUSE profile, including the
surviving anchor and all 65,536 zero bytes, and exported cleanly. This is
live behavior, not a durability or crash-recovery result.

`generic/486` runs `attr_replace_test` on scratch. It creates a one-byte
`user.world` with `XATTR_CREATE`, closes and reopens the file, and grows
the value with `XATTR_REPLACE`. The model proves that the successful
replacement leaves unrelated bindings untouched, that create-only on a
present key and replace-only on an absent key leave the map unchanged,
and that the row's schedule yields the expected values. In the companion,
`ENODATA` and `EEXIST` must leave the entire user-attribute map unchanged;
it then checks inode identity across descriptor reopen and compares every
replacement byte. The original C helper and this stronger companion were
run separately from the `generic/486` scratch harness on strict FUSE. This
is not an upstream row pass, a proof of an on-disk format conversion, a
crash test, or a native-carrier result.

## Rename results and identity: generic/023–025

The three rows exercise ordinary replacement, `RENAME_NOREPLACE`, and
`RENAME_EXCHANGE`. Each uses every ordered pair of absent name, regular
file, dangling symlink, empty directory, and nonempty directory. It does
this in one directory and across two directories, for 50 cases per flag.
The rows print the resulting types on success, or the error on refusal.
The helper reports `EEXIST` as `ENOTEMPTY` for ordinary rename.

`Rename.v` proves that a refused operation leaves both bindings unchanged;
a successful non-exchange move removes the source name and preserves its
identity at the destination; and a successful exchange swaps both identities
and is reversible by a second exchange on the same pair. The extracted
schedule and outcomes reproduce the three pinned output files. This is a
live two-name contract: it assumes distinct names, no aliasing or competing
actor, and existing unrelated parents for cross-directory operations. It
does not model directory ancestry, link counts, racing lookup or persistence.

The Linux companion calls `renameat2` once per case. It compares the result
and both names' device/inode pairs, regular-file bytes, symlink targets and
nonempty directories' child identities and bytes. Unlike the upstream row,
it checks both names after refusals. Its fixtures are private and it stops
on the first disagreement, leaving that case intact. Run the normal Linux
proof gate for a host control, or use `check.sh --observe EMPTY_PRIVATE_DIRECTORY`
on the selected mounted carrier.

On the writable strict FUSE build at `c6debc5`, all three pinned rows
passed without skips. A separate fresh mounted Pool matched all 150
companion cases (60 successes and 90 unchanged refusals) and exported
cleanly. These runs do not establish native K7 conformance or crash recovery.

## Sparse write and truncate (`generic/014`)

The pinned row runs 10,000 seek/write/truncate iterations on one file and
checks completion. It does not read back the bytes. `SparseTruncate.v` models
one live, open regular file. It proves exact EOF, prefix preservation,
zero-filled holes and growth, and that discarded bytes stay zero through an
arbitrary sequence of writes and resizes unless a committed write covers
them. A refused resize, or an empty committed write prefix, leaves the model
unchanged. The model takes the committed write prefix and truncate outcome as
inputs; it does not decide which errors to return.

The extracted observer checks bytes, EOF, cursor preservation across truncate,
and descriptor identity after each operation in a separate deterministic
companion schedule. It tries a refused truncate through a read-only descriptor
and checks the already-open writable descriptor again. `check.sh` runs this
companion on the host control filesystem, or with `--observe` on the supplied
mount. It checks logical bytes, not block placement, partial-write error
selection, crash durability or recovery. It is not the upstream runner.

## Space exhaustion and reuse (`generic/015`)

The pinned row formats a 256 MiB scratch filesystem, writes zeros until
`dd` reports ENOSPC, checks that the file is nonempty, and removes it. After
`sync`, available space must be within 1% of the starting value. The row does
not compare the written bytes or attempt a new write. The literal gate in
its script is `generic`, but the pinned `_scratch_mkfs_sized` has no `fuse`
or `tidefs` branch and explicitly skips those types. Neither guest normally
selects the row. This is a formatter limitation, not lack of an ENOSPC contract.

`FillSpace.v` checks an isolated fill's append prefix and refusal. It assumes
a granted byte budget rather than deriving physical capacity from `statvfs`.
Unlink transfers the file's charge to pending reclaim. Across arbitrary
append, unlink and reclaim steps, neither the fill nor partial reclaim can
create capacity, and full reclaim restores the original budget. A separate
lemma checks the admission boundary: spending bounded queued and new demand
must leave room for publication. It assumes a sound bound on demand and a
common capacity authority; it does not calculate filesystem metadata costs
or prove physical reclaim, export, or crash recovery.

## Default row observers

For `001`, `002`, and `004`, the patched upstream row runs an additional
observer in a fresh directory under its own `TEST_DIR`, before teardown. Its
result is separate from the upstream output. Both guests require a matching
observer result **and** a passing upstream row. A missing helper, broken report,
or inconclusive run is not a pass. These three observers check a companion
workload, not the upstream script's exact syscall trace.

`Links.v` models the successful and refused namespace edits behind the
regular-file link-count row (`tests/generic/002` in xfstests v2023.05.14).
`link_names` and `unlink_names` describe every key after each successful edit;
`link_count_step` and `unlink_count_step` give the change in *each* inode's
count, not just the edited inode. Refusals preserve the whole directory. A
held descriptor identifies its inode even when no path does. The model uses
unbounded naturals; the executable test uses 21 small name keys and two inode
identities. It assumes an isolated directory and serialized calls without
resource exhaustion. It does not model a crash or directory link counts.

Run `proofs/xfstests/check.sh --guest-controls` to check FUSE guest staging,
mount readiness, cleanup, and row reporting on the host. The guest emits
`PASS: xfstests_summary` only if every requested row passed and cleanup succeeded.
A blocked or skipped row retains that classification. These controls neither
start a VM nor count as mounted xfstests passes.

The FUSE host wrapper requires a zero QEMU exit without a timeout and
an exact `TIDEFS_FUSE_XFSTESTS_DONE` line from the guest. The guest emits
this line after teardown and the final `sync` return, before poweroff.
Without it, even a zero QEMU exit blocks the overall run. A completed row
keeps its own verdict, and an observed row failure still makes the run
fail. On timeout, the wrapper only adds a row failure if the last exact
start line for a requested row has no verdict. It ignores start text inside
other log lines and starts for unrequested rows. The host control supplies
simulated VM outcomes to the wrapper's report code and checks the published
JSON, manifest, and command status. It also runs the manifest command
through the same launcher parser with different ambient defaults. The
rerun preserves the selected rows, effective VM and per-row deadlines,
guest geometry, kernel paths, and diagnostic settings, including paths
with quotes, backslashes, tabs, or Unicode. Run the command from the same
checkout and working directory with the same external files and host
capabilities. It writes the report at the recorded output path.

In the FUSE guest, a daemon readiness message does not establish that the
scratch mount has the requested write mode. The mount helper checks the
matching entry in `/proc/self/mountinfo`: a writable request needs `rw` on
both the mount and the superblock; either `ro` makes the view read-only.
Missing or contradictory mode flags do not establish readiness. This check
does not certify atime behavior; `generic/003` checks that at its stat sites.

The K7 validation CLI gives each invocation a fresh workspace under
`TIDEFS_K7_TFS_XFSTESTS_TMPDIR`. With `--output`, the destination is for
publication only: a retry does not read a previous guest report from there.
`--keep-tmp` retains this invocation's workspace for inspection. Use different
output directories to keep each attempt's published logs.

K7 accepts numbered xfstests rows (`generic/009`), same-group ranges
(`generic/007-009` or `generic/007-generic/009`), and named TideFS probes
such as `tidefs/keep-size`. Bare names like `qemu_boot` identify setup events,
not tests. The CLI rejects invalid or overlapping selections before building
a VM. The standalone launcher checks its expanded selection before starting
QEMU. Accepting a name does not establish that the row ran or passed.

The guest writes progress after each row. When the runner exits, even with
code zero, the host checks the report against the list it sent to that VM. It
keeps observed outcomes, marks missing rows as `harness-fail`, and recomputes
the totals. A malformed report or one declaring a different selection cannot
establish any result for that invocation; the original is saved as
`validation.json.invalid`. Two verdicts for one requested row, even two
passes, count as one `DuplicateRequestedRow` harness failure. The original
report is saved; single verdicts for other rows and repeated infrastructure
observations are preserved. In isolated mode only the VM assigned a row can
supply its result. These checks cover reporting, not filesystem behavior.
The host controls use `jq` and a stand-in runner; they do not build a VM.

If the host wrapper catches HUP, INT, or TERM after accepting the selection,
it stops the runner and publishes an interruption report to `--output`. It
keeps reported serial rows, or indexed results from finished isolated VMs,
and marks unaccounted rows as harness failures, not product failures. The
standalone QEMU launcher uses the same accounting but records its own
interruption. Both preserve the signal exit status. If the wrapper cannot
finalize the report, its exit handler retains the workspace rather than
publishing raw progress.

In the K7 guest the VM configuration assigns different serials to the test and
scratch images. Initial pool creation and `mkfs.tidefs` use those roles, not
disk enumeration order. The formatter refuses a mounted, claimed, partitioned
or read-only target; it does not unmount anything to make the check pass.
For `--size-bytes`, it checks capacity and alignment before modifying storage,
and directs the wipe and pool creation through the size-limited mapping. These
checks assume the private guest runs one row at a time without disk hotplug:
the exclusive-open check is released before the formatting tools open the disk.
They are test-fixture safeguards, not TideFS's product device-admission policy.

Run `proofs/xfstests/check.sh` with Rocq 9.3, `rocqchk`, OCaml with Unix
and compiler-libs, Python 3, and a C compiler. It runs the guest controls,
checks the proof objects, compares the extracted OCaml with the checked-in
oracles, and runs the observer tests. The compiler's lexer identifies the
OCaml token boundaries so line wrapping is ignored without changing
identifiers, literals or operators. The link observer compares real link,
unlink, lstat and fstat observations in a temporary **host control** directory.
The driver binds model IDs to actual `(device, inode)` pairs on open. It walks
one to twenty names and back, tests refused edits and reuses the last unlinked
name for a different file while holding both descriptors.

To check a mounted carrier, supply `--observe /absolute/path` to the same
command. Use an **exclusively owned, initially empty scratch directory**. The
observer creates and unlinks files there. On a mismatch it exits nonzero and
leaves that directory for inspection. It does not provision, mount, identify
or unmount TideFS: establishing the intended mount is the caller's job. A
matching host run is not evidence that TideFS passed the upstream row. Neither
one run nor the mathematical counting law is a proof of the FUSE adapter.

`CopyChain.v` models the copy/rename/remove schedule in `generic/001`.
`round_exact` proves that after any positive number of copies, `.last`
contains the head's full byte image, the head remains intact, and no numbered
copy survives cleanup. Zero copies leave the previous `.last` alone.
`interleaving_projection` proves that successful edits on disjoint chains do
not change another chain's operation history. These are sequential, successful
file operations, not a proof of `cp`, rename durability or crash recovery.

The same `check.sh` runs five rounds of 200 real `cp` calls and checks all
names, lengths and bytes against the extracted model before copying, after
copying and after cleanup. The flat fixture has distinct equal-length files,
a zero-length file and files crossing a 4 KiB boundary. It deliberately
changes the heads between rounds and skips a different chain each time, so
substituting an old tail is observable. These are stronger data checks than
the upstream row's conditional head/tail `cmp`; the driver does not run its
shell script, nested-directory fixture, fill utility, or exact random seed.
When specifying `--observe`, budget for 1,000 copies on the scratch mount; an
unsupported operation or insufficient space stops the observation, not a pass.
If `cp` exits successfully but its destination is absent or not a regular file,
the observer reports a model mismatch. A `cp` that exits unsuccessfully makes
the observation incomplete instead. `test_copy_verdict.sh` exercises both
outcomes with private helper stand-ins, outside the observed mount.

**Mounted evidence (pool-backed FUSE only).** On arm64 Linux 6.12.115, the
observer completed all 1,000 copies on a fresh TideFS `cbbeda8b` writeback
mount, matched the extracted model, and removed its fixture. On a separate
fresh mount, the unmodified upstream `check generic/001` with its real `fill`
helper did not finish within 420 seconds on the debug build. The release build
at `cffc01ce` passed the unchanged upstream row on another fresh mount:
`Ran: generic/001`, `Passed all 1 tests`. The smaller model fixture is a
separate check, not a substitute for that result.

`Tmpfile.v` models the one-handle, one-destination trace in `generic/004`.
It distinguishes an anonymous file, a published file with a live descriptor,
a detached open inode and a file reachable only by name. Publication retains
bytes, close drops only the descriptor, and unlink drops only the name. The
full-write/read row theorem holds for any payload. A read-only tmpfile open
returns `EINVAL`; refusal of an unsupported writable open is **not** a pass
of the supported profile. Partial I/O, multiple concurrent handles, crash
recovery and FUSE negotiation are outside this model.

`check.sh` also extracts the complete 4096-byte row plan and compares it with
`tmpfile.trace`. Linux `check.sh --observe DIR` also runs the tmpfile observer.
To run it alone, use `python3 proofs/xfstests/observe_tmpfile.py DIR`
on an exclusive empty directory with procfs available. The driver needs no
proof toolchain: it compares actual return counts, payload, inode identity,
descriptor and namespace observations after each call against that plan.
`Tmpfile.v:named_exactly_one` relates the single allowed name to the inode’s
link count. The observer checks `st_nlink` on every available descriptor: zero
before publication, one after it. `test_tmpfile_links.py` publishes an extra
hard link outside the observed directory. The bytes, inode number, and
observed directory listing still match; the link count must reject it. Missing prerequisites are not a match. Keep a passing
Linux control filesystem distinct from an identified TideFS mount; the same
script can check either. On non-Linux hosts the formal checks still run.

**Mounted evidence (pool-backed FUSE only).** On an arm64 Linux 6.12.115 guest,
`tidefsctl pool mount` mounted a disposable file-backed pool with writeback
enabled. The observer above matched the extracted trace on that mount.
Separately, `xfs_io -T` wrote and read 4096 bytes and published the inode with
`flink`; the resulting file had size 4096 and one link. These runs exercised
the opcode-51 callback, not just the engine helper.

**Upstream rows.** On the same Linux version, TideFS `cbbeda8b` passed the
unmodified upstream `check generic/004` (anonymous-file publication and
read-only refusal) and `check generic/002` (hard-link counts up to 20 and back
down). The two tests ran separately on the same freshly created FUSE mount.
These results do not cover the kernel module or crash recovery.

To repeat the upstream rows, use a disposable Linux guest with `/dev/fuse`,
`tidefsctl` on `PATH`, and a built xfstests v2023.05.14 tree
(`33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce`) with its runtime dependencies.
The guest needs a working Bash, kmod `modprobe`, `xfs_io`, `ltp/fsstress`,
the generated `tests/generic/group.list`, and the helpers for the selected
rows (`src/fill` for `001`, `src/lstat64` for `002`, `src/permname` for `006`,
and `src/nametest` for `007`). Use an optimized
`tidefsctl` build for the copy row. Run as root:

```sh
proofs/xfstests/run-mounted-rows.sh /absolute/path/to/built-xfstests generic/001 generic/002 generic/004
```

Pass just `generic/001` to run the copy test alone, or use `run-mounted-links.sh`
as before to run just `004` and `002`. The runner rejects unknown or duplicate
rows before creating a pool. It creates a sparse 2 GiB pool device in a
private directory under `/tmp`, then starts `tidefsctl pool import --foreground`.
It checks the mount source and type
around each row, and requires a separate four-line `check.log` accepted by the
single-row decoder. Each upstream `check` inherits the mount in a private mount
namespace (`unshare --mount --propagation private`). This lets its section
cleanup unmount the test device without detaching the runner’s mount. The
runner unmounts the fixture and prints the retained directory
for inspection; discard it after reviewing the logs. On the Alpine guest,
musl-linked Bash emitted an extra diagnostic when writing `oom_score_adj`,
which correctly failed the output comparison. Using glibc-linked Bash fixed
the guest without filtering the output or changing the upstream test.

## Worker identity and workload completion: generic/013

The row starts three runs: one worker, twenty workers, then four workers with
an eight-operation selection. The pinned parent discards child wait statuses.
A worker can exit during setup and the row can still print its expected
output. With capture enabled, the packaged parent checks fork and wait
results. After all children exit, it looks up each worker's `p<hex slot>`
directory and compares its device and inode with the child's initial `stat`.
Replacing a directory under the same name is a mismatch.

The checker reads worker reports in the order they were written. A child
can report before its parent logs that fork, but not after the parent has
reaped it. The parent starts waiting only after the launch loop and checks
the directories only after the last wait. A trace that moves a directory
check earlier cannot establish that the directory survived the workload.

`FsStress.v:accepts_exact` requires one report per slot, a normal zero exit
for each launched PID, distinct worker directories, and 1,000 returned
operation handlers per worker. In the last run all returned handlers must
belong to the eight selected operations. Completion order, seed, and exact
operation frequencies are not fixed. A handler can return without issuing a
syscall or after an expected refusal: the count does **not** establish 25,000
successful filesystem operations. The checker compares identities at two
points; it does not prove that a directory was never rebound between them.

Both VM harnesses require a complete matching trace and an upstream pass.
The host control compiles the packaged wait and directory observer, forks
native children, and uses `lstat` calls in place of random handlers. It tests
process accounting and end-of-run namespace observations, not the Linux
`fsstress` binary, its random workload, or its filesystem consistency check.

## Collapse-range bytes and maps: generic/012, 016, 021, 022

The pinned row runs 14 collapses on one file. Its last case writes five
identical 64-KiB blocks and removes the first two. Trimming the last two
instead yields the same file length and digest. The guest harnesses keep the
upstream checks, including FIEMAP, and run a companion workload on a separate
temporary file in `TEST_DIR`. The companion uses the same range operations
but fills each written block with a byte identifying its write and position.
It records the entire file before and after each collapse. Both guests check
the mount ID of the open fixture against the configured filesystem type,
device and test directory. Every `xfs_io` command and snapshot uses that
held file. For each reservation, punch, and collapse, the collector requires
one `strace` record naming the fixture and matching the expected flags,
offset, and length. A reservation can leave all bytes unchanged, so a zero
`xfs_io` exit and matching snapshots alone cannot establish that it succeeded.
A recorded syscall error fails a complete trace. A missing or mismatched
record leaves the result inconclusive; the guest does not publish that trace.
If the name has been replaced, cleanup leaves the replacement alone and the
row does not publish the trace. In the last case,
`B C D E F` must become `D E F`, not `B C D`.

`Collapse.v:cut_source` proves that bytes before the cut keep their source
index and surviving bytes after it come from one range length farther on.
`cut_length` gives the new EOF; `aligned_cut` connects the block model to the
byte operation. The checker compares all 28 images and their lengths. A
malformed or incomplete trace is inconclusive, even if an earlier image
disagreed. This is a logical-byte check, not a proof of physical relocation,
crash persistence, unsupported-operation handling, or the Linux kernel.
The host control uses ordinary byte writes and simulated syscall records.
The guest companion runs `xfs_io` under `strace` for the range operations.

`016` retains the inode as `012` does, but omits the optional syncs before
collapse. `021` and `022` use a fresh inode per case, with and without those
syncs respectively. The model checks that removing a sync does not change
logical bytes or logical range classes. It does not assert the visibility or
durability of a dirty page on the carrier. Its FIEMAP projection maps holes
and extents to the source cell selected by the collapse and merges written
and unwritten extents, as the upstream filter does. All 14 projected maps
for each row match the pinned output after normalization to 64 KiB cells.

On writable ordinary FUSE (`c6debc5`), the pinned runner skipped `016`,
`021`, and `022` at the FIEMAP prerequisite. The three traced
`FS_IOC_FIEMAP` calls returned `EOPNOTSUPP`. The runner's exit 0 and summary
line do not make those skips passes. See the [FUSE carrier contract](../../docs/FUSE_BINDING_STRATEGY_AND_FEATURE_MATRIX_P1-05.md#3-opcode-coverage-matrix).
Native K7 conformance for these schedules is unverified.

To check the K7 engine's allocation count separately, request
`--tests tidefs/collapse-blocks`. The probe writes two bytes with a hole
between them and checks that `fstat` reports one 512-byte unit. Collapsing
the first filesystem block removes one written byte; the other must move
left and still account for one unit. K7 counts the surviving mapped bytes
before rounding, just as it does after writes. This is a check of K7's live
extent accounting, not a general rule about physical disk usage. If the
initial sparse layout cannot be established, the probe is inconclusive.
If the kernel refuses the collapse, the probe compares all the original
bytes, EOF, and block count. An observed change is a failure; an unchanged
file after refusal is not a successful collapse. K7 prepares shifted data
and extents before updating either one under the mounted-engine lock. This
covers live allocation failures, not crash recovery or on-disk atomicity.

`--tests tidefs/truncate-regrow` checks the size changes used to prepare a
retained file. It writes and syncs three blocks of nonzero bytes, shrinks to
17 bytes into the second block, and grows back to the original EOF. It reads
the whole file through the same descriptor after each step. The prefix must
survive, the discarded suffix must read as zeros on regrowth, and growth must
not increase K7's block count. A refusal that changes the previous image fails;
an unchanged refusal does not establish a successful resize. `Collapse.v` proves
the prefix-and-zero-suffix rule for the row's logical image. The proof does
not cover allocator failure or the kernel page cache.

`--tests tidefs/write-overlap` overwrites across a block boundary, then writes
across the old EOF. The probe checks the full image and EOF through the same
descriptor before and after `fsync`. On a short write only the reported prefix
may change; on refusal the initial image for that write must survive. Neither
outcome earns a pass. The probe does not inject memory or device errors.

K7 prepares the buffer edit before writing to backing storage. With buffering
alone, it installs the replacement extent map before publishing new bytes or
EOF. Choosing a physical range does not consume it; installing the map advances
the allocator. These ordering rules do not make a sequence of in-place device
writes atomic or establish crash durability.

`--tests tidefs/direct-read-prefix` checks the same open file description
through two descriptors on the selected K7 pool. A positional direct read
must leave the shared offset alone. A sequential direct read must advance it
by exactly the number of bytes returned, including a short read at EOF. The
probe checks the bytes on both sides of that short read, then reads again at
EOF. If the fixture cannot enable `O_DIRECT`, it does not fall back to buffered
I/O or report a pass.

Run `sh proofs/xfstests/test_direct_read.sh` on the host to exercise the K7
read loop with allocation, engine, and destination-copy failures at successive
chunks. This checks that the loop returns the copied prefix and advances its
request cursor by that amount; it does not exercise Linux's page cache or
establish that a mounted filesystem admits a direct-I/O request.

`--tests tidefs/direct-write-position` opens the held fixture again with
`O_DIRECT | O_APPEND`. It issues positional writes at offset zero, first
with `RWF_NOAPPEND` (overwrite) and then without an override (append).
After clearing `O_APPEND`, it checks `RWF_APPEND` and an ordinary overwrite.
Each call must leave the descriptor's cursor alone. After each write, the
probe reads the same inode twice: first through the buffered descriptor, then
through the direct descriptor. Both must return the expected bytes and stop
at the expected EOF. A short write may commit only its reported prefix; a
refusal must leave the file unchanged. Neither earns a pass. If either read
contradicts the expected image, the diagnostic identifies which view disagreed;
it does not identify whether the write, the cache, or the read caused it.
This row does not test concurrent append or crash recovery.

Run `sh proofs/xfstests/test_direct_write.sh` to test the K7 write iterator
with host callbacks. The source copy must happen outside the exclusive
mapping lock; cache invalidation and engine writes must happen inside it.
The control checks bytes, EOF, cursor and iterator consumption after a
partial copy, a short write, and failures before and after the engine write.
It checks lock ownership, not kernel page faults or mounted progress.

`--tests tidefs/punch-zero` checks a related distinction on K7. It writes
three different blocks and punches or zeroes the middle block on separate
files. Both edits should clear just the middle bytes without changing EOF.
A punch should leave a hole and reduce the block count; a full-block zero
should leave an unwritten mapping and preserve the count. If an edit is
refused, the probe checks the original bytes, EOF, count and middle-block
mapping. An unchanged refusal is inconclusive, not a pass. The probe does
not induce memory pressure or test crash recovery. It also checks each edit
at a half-block offset: bytes outside the range must survive, but the test
does not prescribe how a successful partial-block edit is allocated.

`tidefs/punch-zero` and `tidefs/reserve-holes` check logical extent classes,
not physical addresses. K7 sets `FIEMAP_EXTENT_UNKNOWN` on both written and
unwritten extents; `FIEMAP_EXTENT_UNWRITTEN` distinguishes the two. A record
with `FIEMAP_EXTENT_DELALLOC` does not establish a completed allocation.

Run `sh proofs/xfstests/test_sector_write.sh` with `rustc` on `PATH` (or set
`RUSTC`) to check K7's storage writer with host callbacks. Zeroing bytes
128–255, as in `generic/009` case 17, needs the old sector to preserve its
neighbors. A whole-sector zero does not. This control checks the bytes and
the reads issued; it neither mounts a pool nor tests the block device.

`tidefs-kmod-extent-validation` now runs `tidefs/truncate-regrow`,
`tidefs/punch-zero` and `tidefs/reserve-holes` on the same pool-backed K7
runner. Use `--output PATH` for its JSON report. The command succeeds only
if all three probes pass and the runner reports no infrastructure failure.
Missing, skipped, or deferred rows cannot certify the matrix. The general
xfstests runner has the same opt-in policy (`--require-all-pass`); its
default still distinguishes skips from product failures.

## Directory stress workers: generic/011

The row runs one worker, five workers in separate directories, then five
workers in one directory. The original parent divides each wait status by
256, so a worker killed by a signal can look like a successful exit. The
packaged parent now retries an interrupted wait, reaps every child it
launched, and fails on a signal or a nonzero exit. Each worker records its
assigned directory and its actual loop counts: 1,000 create attempts, 2,000
scramble attempts, and 1,000 cleanup scans. After reaping the workers, the
parent lists the row's private directory, before xfstests removes it.

`DirStress.v:accepts_exact` proves that acceptance requires one distinct PID
per launch slot, exactly the planned worker reports, a normal zero exit for
each PID, and an empty final directory. Workers may finish in any order. Both
guest harnesses require this trace as well as an upstream row pass. An
incomplete trace cannot establish that the workers finished.

The counts measure attempts, not successful syscalls. In the shared directory
another worker can remove a name between `lstat` and `unlink`; the checker
does not fail that race or certify each operation's result. `last_sweep_empty`
proves a narrower cleanup property: if only removals remain, a sweep that
leaves each modeled name absent when visited leaves the namespace empty.
The runtime checks emptiness directly; it does not infer it from loop counts.

## Database records after reopen: generic/010

The row inserts 1,000 records, closes its database, reopens it read-only,
and runs five sequential and five random passes of 1,000 lookups each.
`dbtest` checks only the first 100 bytes of each 976-byte payload to compute
the 16-bit checksum. Corruption in the remaining 876 bytes can leave the
upstream output unchanged. Both guest harnesses require a binary trace of
the insert and fetch results as well as a passing upstream row. The trace
contains the initialized data, not struct padding or the unused `align` field.

`DbRecords.v` models insert-only database semantics: the first successful
insert for a key binds its payload, and a duplicate cannot replace it.
`first_across_load` proves this for any insertion history. `sequential_covers`
shows each stored key occurs in the sequential cycle; `load_bound` bounds the
number of keys by the number of insertion attempts from an empty database.
The checker compares all 976 bytes on every fetch, including random lookups,
without assuming a particular random seed. The packaged helper tracks a key
only after a successful insert; zero is a valid key, not a false return value.

A complete trace is about 10.8 MB. A missing reopen marker, interrupted pass
or incomplete cleanup marker is not a pass. The model checks observable DBM
results across an orderly reopen; it does not prove a DBM implementation,
disk format, concurrent-reader behavior, or crash durability. The native
macOS control uses its ndbm backend's `.db` cleanup, not Linux's `.dir` and
`.pag` files.

## Zero-range extent maps: generic/009

This row checks both file bytes and a particular FIEMAP layout. Its output
filter merges adjacent runs of the same type; it also infers the previous
run's end from the next run's start. For example, `[0..126]` followed by
`[128..383]` can print as if sector 127 were covered. Both guest harnesses
check the reported endpoints before that merge. They also decode the numeric
FIEMAP flags before the upstream filter assigns a class. For example,
`0x902` has the `0x800` unwritten bit set, but the pinned filter reports it
as data. The independent checker rejects that extent where written data is
expected. Neither check replaces the upstream byte checks or row pass.

`ExtentMap.v` models writes, reservations, and zeroing on the five 64-KiB
regions used in the first 16 cases. Reserving already-written space does
not replace the data. Two passes start fresh per case; two retain the
previous state except where the row explicitly removes the file. The 17th
case uses the measured block size rather than the extent length rewritten
by the upstream output filter. Before each workload command, the collector
checks the configured test mount on the open directory and file. It passes
the held file to `xfs_io` through `/proc/self/fd/0`, then measures EOF with
`fstat` on that same file. Each map must carry the mount identity expected
by the guest runner. Replacing the fixture name during the command invalidates
the capture if the replacement is still present when the command returns.
Upstream checksum and reference-file comparisons still use the original names;
this is not an atomic snapshot against concurrent writes or renames.
A successful filter does not establish that `xfs_io` succeeded: it can print
an entire map and then exit nonzero. The collector records each successful
workload invocation separately from the map stream. It publishes the trace
only after all 68 map commands and the four case-16 reference-file commands
have completed successfully in order. The reader requires the final
`producers-ok` line before returning either a match or a mismatch. A trace
without it is inconclusive, even if all the extents look correct. This checks
process exit status, not the status of each syscall inside `xfs_io`.

If the collector cannot verify the fixture's identity, the row stops before
the next workload command and records the reason in `009.full`. The runner
compares the output produced so far with the same number of bytes from
`009.out`. It reports **not run**, not a pass, only if that prefix matches,
no earlier producer failed, and the usual post-test health checks succeed.
A bad checksum before the interruption therefore remains visible. An
`xfs_io` error is not an identity refusal, even if it returns status 77.

For the first 16 cases, `accepted_aligned_sector` proves that each accepted
sector class agrees with applying the region edits at sector offsets and
lengths multiplied by 128. It assumes the starting states agree at that
sector; it does not require the file to start empty. The proof does not cover
case 17's unaligned byte edit or establish what a filesystem will allocate.

The host replay takes commands from the packaged row rather than supplying a
map by case number. It updates bytes on a temporary file and simulates sector
classes for the supported commands. The clean row must match the pinned
`009.out`, including checksums and the final hexdump of each phase. The
extracted checker independently judges the captured maps. This tests that
the workload and oracle agree; the replay does not issue FIEMAP to TideFS.

`accepts_exact` proves that acceptance requires complete, ordered coverage
with the expected sector classes. `split_span` proves that splitting a run
without changing its class does not change the result. Physical addresses
and allocation beyond EOF are not compared. The decoder trusts `xfs_io`'s
printed ranges, explicit holes, and flag words. It tests the unwritten bit
without treating other bits as evidence about placement. A legacy label-only
trace, a missing capture, or a malformed flag is inconclusive. Within each map,
the printed record numbers must start at zero and advance by one, including
holes and records past EOF. A numbering break or a nonempty file with no
printed records leaves too little evidence to judge the sector layout. An
explicitly reported hole, by contrast, can contradict an expected extent. Numbering
alone cannot detect a missing final record; the checker still relies on the
successful producer and collector for the end of the stream. A complete map
with a gap, overlap, wrong class, or wrong EOF fails. These classes are the
pinned test's expectations, not a filesystem-independent promise about how
zeroes must be stored.

The opt-in K7 probe `--tests tidefs/reserve-holes` reserves across a file
that already contains written data, an unwritten block, and three holes.
It checks each block's mapping, the file bytes, EOF and block count, both
within EOF (`KEEP_SIZE`) and when extending the file. A successful reservation
must fill the holes without changing the existing data. Repeating it must leave
the same extent classes, bytes and block count. `ExtentMap.v` proves the class
properties in `reserve_changes_exactly_holes` and `reserve_idempotent`.
A changed file after refusal fails the probe; an unchanged refusal does not
establish support. This tests the live logical map, not physical capacity or
persistence across remount.

To check the kernel module's byte-level FIEMAP flags independently of
`generic/009`, run `tidefs-k7-vfs-xfstests-validation --tests tidefs/fiemap-alignment`.
The probe verifies the pool device, writes and syncs one filesystem block,
and queries both the block and a one-byte subrange. It checks the offsets
and length **returned** by the kernel: if any is unaligned, the record must
include `FIEMAP_EXTENT_NOT_ALIGNED`. If both queries return only aligned
extents, the result is inconclusive, not a pass. This opt-in check does not
run or credit an upstream xfstests row.

Run `tidefs-k7-vfs-xfstests-validation --tests tidefs/fiemap-last` to check
when a caller can stop fetching extents. K7 sets `FIEMAP_EXTENT_LAST` when
the returned record reaches the last mapped byte within EOF, not merely the
end of the requested range. The Linux FIEMAP documentation also describes
filesystems that use the range-relative convention; this check is specific
to K7. The probe writes two separated blocks, extends EOF to leave a hole,
and checks both a short query and a one-record output buffer. It accepts a
whole extent or a clipped one and judges the flag by the **returned** end.
If the probe cannot establish the final mapping and empty suffix, it reports
no witness. It assumes no concurrent changes to the private fixture.

Run `tidefs-k7-vfs-xfstests-validation --tests tidefs/keep-size` to check the
kernel engine's response to a past-EOF reservation. The probe tries ordinary
`KEEP_SIZE` allocation beyond an empty file, then `ZERO_RANGE | KEEP_SIZE`
across EOF on a second file containing two different nonzero blocks. Both
use the selected pool and require the post-EOF block to be unmapped initially.
`refusal_misses_zero_iff` in `ZeroRange.v` proves that comparing the original
bytes misses an erroneous in-file zero exactly when all affected bytes were
already zero. The nonzero second block rules this out for the crossing case.

On `EOPNOTSUPP`, EOF, readable bytes, block count and the empty tail map must
remain unchanged. On success, EOF must stay fixed, the zero-range operation
must clear only the second block, and FIEMAP must cover the entire requested
post-EOF block after `fsync`. A missing or partial map after success fails;
a failed ioctl or a delayed allocation is inconclusive. The output says
whether the kernel refused or mapped each request. Passing the refusal check
does not establish allocation support. A map is evidence about the live file,
not proof that the allocator reserved physical capacity or that the map
survives remount. This probe does not run or credit `generic/008` or `009`.

## Sparse seek offsets on the kernel mount

Run `tidefs-k7-vfs-xfstests-validation --tests tidefs/sparse-seek` to check
`SEEK_DATA` and `SEEK_HOLE` across the Rust/C boundary. The probe writes one
byte past 4 GiB, syncs it, and seeks from that byte to data and to the hole at
EOF. After each call it reads the descriptor position with `SEEK_CUR`: success
must install the returned 64-bit offset; an `ENXIO` at or past EOF must leave
the previous position alone. The Rust resolver searches only the readable
range. The Linux callback owns the descriptor position, not the extent map.
This does not require the sparse prefix to have any particular layout and is
not a `generic/009` pass or a test of the FUSE path.

## Zero-range contents and EOF: generic/008

The row writes two blocks of `A` and `B`, zeroes a range, and reads back the
original two blocks. For each of its four block sizes, one range extends the
file by one byte. Keeping the old EOF or writing a nonzero byte at the new
end would leave the upstream readback unchanged. Both guest harnesses also
check the command status, file length and every byte after each of the 36
commands, before the next truncation. No second zero operation is issued.

What if the operation zeroes the right bytes but silently keeps the old EOF?
`zero_keep_prefix` proves that every byte in the upstream readback still
matches. `row_keep_size_rejected_iff` proves that the full snapshot rejects
this result exactly when the offset is `b-1` and the length is `b+2`, where
`b` is the row's block size. Those are cases 7, 16, 25 and 34 of 36. In each,
the byte at offset `2*b` must exist and be zero. In the other 32 cases, keeping
the old EOF is correct. This distinguishes the two behaviors in the model;
it does not establish which one a mounted filesystem implements.

`ZeroRange.v` proves which bytes become zero, which old bytes survive, and
where EOF falls for a successful positive-length zero range without
`KEEP_SIZE`. `accepts_exact` proves that a case passes only for a successful
command and a regular-file snapshot with the expected length and bytes.
That theorem does not show that `xfs_io` issued a syscall. With capture
enabled, the row traces each `xfs_io` invocation separately. The collector
requires one `fallocate` on the test path with exactly `FALLOC_FL_ZERO_RANGE`,
the requested offset and length, and a recorded return value. An absent,
duplicate, or unrecognized call is inconclusive, even if the bytes match.
A refused call in a complete trace is a mismatch, even if `xfs_io` exited
successfully. If the tracer cannot start in the guest, the row still runs
but publishes no witness.

The row holds a file descriptor for each case. It gives
`xfs_io` the corresponding `/proc/self/fd` path and reads the snapshot from
that descriptor. Before each command, the row uses the held descriptor's
`mnt_id` to check the filesystem type, source and root mountpoint in Linux
mountinfo. Both guests require a matching mount record before every case and
supply the expected **test** device and directory, not the scratch device.
A complete byte trace from a different mount, or an older trace without
mount records, cannot establish a pass or a product failure. This lookup
identifies the mount at the observation site; it does not authenticate the
backing media or prove continuous mount policy. The atime collector uses
the same descriptor lookup for the scratch mount; only that collector
interprets its timestamp flags.

Before and after reading, the zero-range collector compares the native
device and inode fields without converting them to OCaml integers. A different
regular file is inconclusive, even if its bytes are correct. A missing or
nonregular entry observed before reading is a mismatch in an otherwise
complete trace. A read error or incomplete trace cannot establish a pass.
The collector writes `call64` records. The checker rejects older `zero`,
`held` and `fd64` records: none of them records the syscall result.

Each collector appends to a temporary trace. If it exits unsuccessfully, even
after writing a full record, that trace is discarded and subsequent cases do
not recreate it. The row renames the temporary trace after the last block
size, and the checker requires all 36 records in order. The model does not
cover physical allocation, erasure, concurrency or persistence.

The host replay uses ordinary writes and synthetic syscall and mount records.
It passes the real held descriptor to the collector in all 36 cases.
On Linux, `check.sh --observe DIR` needs `strace` on `PATH` and permission
to trace a child. It traces actual `fallocate64(FALLOC_FL_ZERO_RANGE)`
calls on files in a private subdirectory of `DIR`. An unsupported call is not a
pass. Neither control replaces running the row on a known TideFS mount.

## Create, unlink and stat history: generic/007

The pinned row runs 100,000 operations on 100 names, then removes the names
it believes are live. `Nametest.v` models this private, single-threaded
namespace. An exclusive create must introduce an inode not used by another
live name. Stat must return the inode associated with that name. Once a name
is unlinked its inode number can be reused. `advance_exact` and `replay_exact`
prove that the extracted checker accepts exactly the modeled transitions;
accepted operations preserve uniqueness of both live names and live inodes.

The packaged row creates a fresh `TEST_DIR/007` and enters it before invoking
`nametest`. An occupied path or a failed directory change stops the row. Its
exit handler uses `rmdir`, not recursive deletion: if the helper leaves files
behind, the row fails and leaves them for inspection.

With capture enabled, the helper records the operation, name and result from
its existing calls, including the stat immediately after a successful create.
The row clears old evidence before invoking the helper. The helper publishes
its temporary trace only after the directory scan, writes, and close succeed.
A recorder error leaves no new witness; it does not change the workload status.
The row now propagates helper failure. Both VM harnesses require the ordinary
upstream pass **and** a complete history ending in successful cleanup and an
empty directory listing. The decoder interns full-width inode numbers without
truncation. A malformed or incomplete trace is inconclusive, even if an
earlier record disagrees with the model. A complete namespace contradiction fails.

A legal history alone is insufficient: 100,000 lookups of an absent name
leave an empty directory without exercising create or unlink. `tally_exact`
proves that the streaming counter counts each of the six outcomes separately,
including `ENOENT` from stat versus unlink. After checking the namespace, the
checker compares these counters and the separate cleanup count with the
installed `tests/generic/007.out`. A legal history with the wrong operation
mix is inconclusive, not a TideFS failure. Rotating the input list by one
changes all 100,000 target names without changing the golden output. The
package therefore generates the seed-1 sequence with the pinned xfstests RNG,
checks its SHA-256, and installs it beside `007.out` as `007.choices`. The
checker compares each operation and name against this reference. A wrong or
unidentifiable attempt is inconclusive, even after an apparent namespace error.
On the right schedule a reported create-close error is a mismatch if the trace
and cleanup are complete. For cleanup the checker requires one unlink attempt
per surviving name, in input-table order. `NametestSchedule.v` proves that the
projected list is strictly increasing and contains exactly the names from 1 to
100 whose last create or unlink was a create. Missing, extra, or reordered
attempts are inconclusive; a reported unlink failure on the expected name is
a mismatch only with complete evidence. These proofs use a supplied schedule;
they do not prove the RNG produces it.

Build `src/nametest` with the pinned suite's `libtest`, as the upstream
Makefile does. Its `lib/random.c` provides `random` and `srandom`. On macOS,
the helper linked to libc instead produced the wrong seed-1 totals and 56
cleanup removes. Linking the upstream generator matched `007.out` byte for
byte, including its 61 cleanup removes. This checks the helper build,
not TideFS. The model does not predict the generator's choices, prove the
physical identity of an inode, or cover concurrency or crash recovery.

To replay the **unmodified** row in a disposable Linux guest, use
`run-mounted-rows.sh /absolute/path/to/built-xfstests generic/007`. Before
creating the pool, the runner runs the same `src/nametest` on 100 names in a
private directory under `/tmp`. It requires normal exit, output identical
to the pinned `007.out`, and an empty directory after cleanup. A mismatch
here means the control failed, not that TideFS failed. The runner then runs
upstream `check generic/007` on the TideFS mount; the separate instrumented
VM tests check the operation history. Neither kind of host control counts
as a mounted result.

**Mounted evidence (pool-backed FUSE only).** On x86-64 Linux 6.8, the
unmodified `generic/007` matched the upstream golden output, then `generic/004`
passed on the same pool. Detaching the mount before `check` in the second
row’s private namespace in a separate control produced a setup failure, not
a pass on the underlying directory. The unmodified row does not record an
operation trace for the extracted checker.

## Directory-name coverage: generic/006

The row creates all six-letter words over `a` through `d` in two directories:
first with one worker, then with four. Its `find .` count includes `.`. A count
of 4097 in each directory does not distinguish `aaaaaa` from a replacement
named `xaaaaa`. Both VM harnesses retain the upstream count and check the
names in each directory after both generators have returned, before cleanup.

`Permname.v:final_partition` proves that each word belongs to exactly one
final-letter group, the assignment used by the four-worker generator.
`files_row_spec` proves that the checker accepts exactly when both listings
contain each valid name once and every observed entry is an empty regular
file with one link. The collector calls `lstat` once per name, without
following symlinks. Invalid filename bytes cannot introduce trace records.
A listed name that disappears before `lstat` is a mismatch on this quiescent
fixture; a failed collector or incomplete trace gives no verdict. This checks
the final entries, not worker exit status, inode identity or crash durability.

**Mounted evidence (pool-backed FUSE only).** The unmodified upstream row
passed on arm64 Linux 6.12.115 with the `cffc01ce` release build. Replay it
with `run-mounted-rows.sh /absolute/path/to/built-xfstests generic/006`.
On a separate mount the capture-enabled row matched all 4,096 expected
files in each phase. In a control fixture on TideFS, replacing one file with
a directory, a symlink, a hard link, or a nonempty file kept the names and
counts unchanged; the checker rejected all four substitutions.

## Symlink resolution: generic/005

The upstream row touches 50 relative symlinks in a single command and looks
for at least one `ELOOP` diagnostic. A shallow link can point at the wrong
regular file without changing that output. Before the row cleans up, both
TideFS VM harnesses capture each link's `readlink` result and the result of
following it with `stat`. The comparison uses the device and inode of
`empty_file`, not its bytes. The last observation is the separate self-link.

`Symlinks.v` proves the exact result for a chain of any length under a given
traversal budget. `accepts_exact` and `row_shape` characterize the row check:
there must be **one** limit with a nonempty prefix resolving to the head and
a nonempty suffix returning `ELOOP`. The cycle must also return `ELOOP`.
The limit is inferred, not hardcoded. `ENOENT`, a different inode, a wrong
link target, or a later success beyond the limit is not a pass. A missing or
malformed trace is a harness failure rather than a filesystem counterexample.
The capture patch writes a `.part` file and publishes the trace only after the
collector exits successfully. A failed collector cannot reuse a previous
trace. The checker also requires a newline after the final self-link record.

`check.sh` compares the packaged OCaml oracle with a fresh extraction and
runs the probe on a private host fixture (or the `--observe` directory).
In the guests it supplements, not replaces, upstream `touch`. It verifies
single-component relative lookup on a stable fixture, not arbitrary POSIX
paths, update permission, time changes, concurrent rename or kernel liveness.

**Mounted evidence (pool-backed FUSE only).** The unmodified upstream row
passed on arm64 Linux 6.12.115 with the `cffc01ce` release build. To repeat
it on the guest described above, run:

```sh
proofs/xfstests/run-mounted-rows.sh /absolute/path/to/built-xfstests generic/005
```

Use a `touch` whose C-locale `ELOOP` diagnostic contains `Too many levels of
symbolic links`. The Alpine musl-linked `touch` printed `Symbolic link loop`
on both tmpfs and TideFS; the unchanged upstream row failed with that wording
and passed with glibc-linked GNU `touch`. No diagnostic was filtered.
Separately, on the capture-enabled row, all 51 observations matched the model:
the first 40 links resolved to `empty_file`, the remaining ten and the
self-link returned `ELOOP`. This is the cutoff observed in that guest, not a
constant assumed by the proof. A collector that wrote the same complete trace
but exited unsuccessfully left no final trace for the harness to credit.

## Timestamp observations: generic/003

Both VM harnesses require `generic/003.atime` before crediting a successful
row. At each of the pinned row's 20 stat sites, `observe_atime.py` opens the
path with `O_PATH|O_NOFOLLOW`. It looks up that descriptor's mount ID in
`/proc/self/mountinfo`, checks the scratch mountpoint, source and filesystem
type, and runs GNU `stat` on the same descriptor. The row compares the three
returned UTC timestamps as usual. A failed collector invalidates the trace;
the row can still finish using ordinary `stat`. A skip remains a skip.

Unchanged timestamps do not prove that a read succeeded. The patched row
records each of its seven file reads (`cat`) and one directory listing (`ls`)
only after the command exits successfully. The decoder associates each receipt
with the next stat sample; the extracted oracle checks the command, path and
position. A failed access or a legacy
stat-only trace is inconclusive, even if all the timestamps match. These
receipts establish command completion, not the contents returned by `cat` or
`ls`.

`tidefs-check-atime TRACE FSTYP SCRATCH_DEV` also checks every stat record against
the guest's configured filesystem and scratch source. `Atime.v:on_scratch_exact`
requires all 20 samples in path and policy order: 3 relatime, 6 nodiratime,
5 noatime, 4 strictatime, then 2 read-only strictatime. Missing or wrong
mount evidence is inconclusive (exit 2), even if the timestamps are wrong.
There is a separate diagnostic (exit 3) when all timestamps match and only
the final two samples show `ro,noatime` instead of `ro,strictatime`. The
FUSE carrier deliberately suppresses kernel atime on read-only mounts.
Neither guest credits this substitution as a pass: unchanged timestamps
under `noatime` cannot demonstrate strictatime behavior on a read-only mount.
Only on a complete sequence can a wrong field change in one of the 13
comparisons count as a filesystem mismatch (exit 1). The checker compares
the full nanosecond strings; it does not measure clock accuracy.

`check.sh` regenerates the extracted oracle and compares it byte for byte.
The collector, procfs, stat, decoder and OCaml toolchain remain trusted. The
mount flags are sampled at the stat sites, not monitored continuously; the
trace does not establish inode continuity across remounts or crash persistence.
Host controls cover the verdicts and capture failure, not a mounted pass of
`generic/003`. The plan excludes the exfat and Btrfs-only branches.

Separately, the model's `read_time` follows Linux v7.0 `fs/inode.c`
(`relatime_need_update`, `atime_needs_update`, `touch_atime`) for the row's
ordinary mapped inodes. The model assumes a successful update when eligible
and uses time already rounded to filesystem precision. It proves read-only
suppression, directory suppression and the conditions for the second
relatime read to preserve the first result. It does not imply a TideFS
frontend supports strictatime or even accepts the required remounts.

## When a focused upstream row counts as passed

Before a kernel-guest row clears the test tree, the harness checks that the
open directory is the root of the selected TideFS block device. It refuses
foreign, stacked, or nested mounts. If xfstests left the test mount absent,
the harness may restore it; it does not mount over an unverified filesystem.
Cleanup stays on the verified directory's mount ID. A failed cleanup stops
the queue. These checks cover guest preparation, not the behavior of TideFS
during the row or concurrent administrative changes to the mount namespace.

For standalone K7 range probes, the mount guard passes its open pool directory
to the probe. The probe creates and removes its fixtures relative to that
descriptor, so replacing `/mnt/tidefs` cannot redirect those operations. Before
reporting either a pass or a product mismatch, the guard checks that the name
still refers to the same directory and mount ID and that the mount table still
matches the selected pool. A failed recheck is a harness failure. These checks
do not rule out a temporary mount change that was reversed before the recheck.

An xfstests row that the kernel cannot run can still produce `Passed all 1 tests`: the pinned `check` counts attempts, not just passes. `RowRun.v` models
`_stash_test_status` and `_wrapup` in v2023.05.14 (`33144e06`). `pass_exact`
proves that a zero exit and the exact records `Ran: REQUESTED_ROW`, `Passed
all 1 tests` correspond to one uninterrupted, passing attempt of that row.
The theorem ranges over arbitrary lists of attempted rows. An expunged row
makes no attempt; an interrupted, skipped, failed or second attempt cannot
satisfy the predicate. The model assumes the runner reports the real outcomes.

`skip_exact` proves the corresponding rule for a skip: the same row must
appear in both `Ran:` and `Not run:`, followed by `Passed all 1 tests`, with
a zero exit. Both VM drivers also require a nonempty `.notrun` reason for
that row before reporting `skip` or `unsupported`. A reason file alone
cannot turn an interrupted or failed check into a skip. The reason is the
runner's explanation, not proof that TideFS lacks the feature.

Both VM harnesses apply the check to a fresh per-row `check.log`, not the test
body's stdout, `.full` diagnostics, or a previous invocation's result. The
shared awk decoder is for this pin's **single, unsectioned** output (blank
line, date, summary). `check.sh` compares the decoder with the extracted model
on skip, timeout-marker, wrong-row, multiple-row and incomplete histories. New
formats are not accepted by default. `failure_exact` covers the converse case:
exit 1 and the exact `Ran`, `Failures`, and `Failed 1 of 1 tests` records
identify a single uninterrupted failed attempt of the requested row in the
model. The shared awk script checks the records; the caller checks the exit
status and any artifacts. A failed attempt alone is not evidence that a
filesystem operation contradicted its model. This checks how a harness credits a row;
it neither runs xfstests nor proves the filesystem operations behind the row.

For FUSE, `report_pass_exact` also proves that the reduced report passes an
operation exactly when it has at least one verdict and every verdict for that
operation passed. An unrelated operation cannot change it. The host decoder
reads complete marked guest records, keys by the entire operation name, and
derives the counters and JSON from the same reduced rows. The comparison
covers all ordered pairs of verdicts and misleading unmarked diagnostics.
This serial protocol assumes a cooperating guest and is not authentication.

## Durable bytes after hard-link and punch edits: generic/056, generic/057, and generic/059

`DataRecovery.v` separates the acknowledged payload from an added alias
and a second file’s fsync receipt. It proves that neither changes the first
file’s acknowledged bytes or EOF. The extracted checker accepts only the
complete 4 KiB image in `056` and the complete 12 KiB image, with its
4 KiB appended pattern, in `057`. For `059` it checks the exact 16 KiB
image: `[8000,12096)` and `[15000,15100)` read as zero and every other
byte is unchanged. The model describes visible bytes, not allocation or
journal sectors. The companion checks inode identity and timestamps at
the mounted boundary, not in the byte-image proof.

Strict and writeback FUSE at `acb808a` recovered both original file
images and both aliases with the original inode and link count of two
after syncing the other file and killing the owner. For `057` the
companion uses file and directory fsync for the initial image, rather
than relying on global sync on an older FUSE kernel. For `059` both
profiles recovered the precise punched image after file-only fsync of
the punches, with unchanged EOF and both mutation times newer than
before the punches. This does not qualify the pinned `dm-flakey` write
drop, a whole-machine power cut, or native K7.

## Timestamp permissions: generic/087

`Atime.v` distinguishes current-time requests from explicit timestamps for
an unprivileged owner, a nonowner without write access, and a nonowner with
write access. A refusal keeps all three timestamps.

As root in a disposable Linux guest, mount a fresh writable Pool with
`noatime,allow_other`, make its mount root traversable by the two test users,
and run `python3 -B proofs/xfstests/observe_utime_permissions.py SOURCE MOUNT`.
The companion creates six files and uses different unprivileged callers with
the same primary group and no supplementary groups. It checks exact errno,
explicit timestamp values, a bounded window for current timestamps, and
unchanged inode, ownership, mode, size and file bytes. Rejected requests must
leave atime, mtime and ctime unchanged. This check does not run the upstream
row or qualify ACLs, privileged callers, native K7, or recovery.

## Linked file extension: generic/090

`DataRecovery.v` models the second file receipt after adding a durable
hard link. The extracted checker requires exactly 32 KiB of `0xaa`
followed by 32 KiB of `0xbb` and rejects stale EOF or a shifted boundary.

On Linux, run `python3 -B proofs/xfstests/recover_linked_append.py TIDEFSCTL SCRATCH`
with an existing scratch directory and permission to create and unmount FUSE
mounts. Each profile uses a fresh file-backed Pool. The companion syncs the
parent after linking, extends the original file, and kills the writing owner
without closing the writer or syncing the parent again. Fresh read-only
import must recover the same inode, both names, two links, and exact bytes.
This tests FUSE owner loss, not the pinned row's `dm-flakey` media cut or
native K7. It does not change upstream row admission.

## Attribute namespace isolation: generic/097

`Xattr.v` models the four exact bindings and verifies that removing the
two `trusted.*` names leaves `user.colour` and `user.vomit` unchanged.
The model assumes a reopened inode starts with its saved attribute map.

The Linux FUSE companion uses `observe_xattr_namespace.py` on a disposable
mount. Run `set SOURCE MOUNT`, cleanly export and reopen writable, then
run `remove SOURCE MOUNT`. After another export, reopen read-only and run
`final SOURCE MOUNT`. Both Strict and Writeback preserved the four values
through the first reopen and only the user values through the second.
Each phase checks exact names, values and witness bytes; the receipts
identify the same inode. This does not run the upstream attr utilities,
qualify permission enforcement, or test power loss.

## Truncate into a hole: generic/098

`DataRecovery.v` models a distant write followed by truncation inside the
hole that precedes it. The checker requires exactly 128 KiB of `0xaa`
followed by 32 KiB of zeros. It rejects a wrong EOF, a shifted boundary,
or bytes from the distant write.

The Linux FUSE companion uses a file barrier in place of the pinned row's
system-wide `sync`. In Strict and Writeback, with and without a barrier
for the distant write, clean export and read-only import preserved the
original inode, exact 160 KiB EOF, and all bytes. See
[`--truncate-into-hole`](../../validation/fuse-zero-range-growth/README.md).
This is not a full upstream row pass, eviction test, or power-loss result.

## Truncate, regrow, and recover: generic/101

`DataRecovery.v` models the selected file image after a shrink, regrowth,
and file sync. The extracted checker requires 64 KiB of `0xaa` followed by
61 KiB of zeros for `foo`, and 253 KiB of zeros for `bar`. It rejects stale
suffix bytes, a damaged prefix, or the wrong EOF.

Run `python3 -B proofs/xfstests/recover_linked_append.py TIDEFSCTL SCRATCH
--workload truncate-regrowth` on Linux with a disposable scratch directory
and permission to mount and unmount FUSE. The companion syncs the original
files and parent, shrinks and regrows each file, then syncs each file
without syncing the parent again. After killing the FUSE owner with both
writers still open, it checks the original inodes and exact bytes on a
fresh read-only import. This is not a full upstream row, `dm-flakey` write
drop, physical power loss, or a check of physical hole allocation.

## Insert-range images and refusals: generic/058, generic/060, generic/061, and generic/063

`InsertRange.v` proves how an aligned insertion preserves the prefix,
adds zeros, shifts the suffix, and grows EOF. Refusing an insertion leaves
its input image unchanged. The extracted schedule covers all 15 stages
for each combination of fresh or reused inodes and optional syncs. It
keeps the explicit sync in stage 13 even in the delayed allocation variants.
The model covers logical byte images, not physical allocation or delayed
writeback. The predicted images match all 60 checksums in the pinned
outputs.

An ext4 loop mount confirmed all 60 success images byte for byte. Strict
and writeback TideFS FUSE at `tidefs@acb808a` instead returned
`EOPNOTSUPP` for all 60 operations on each profile. Each refusal preserved
all prepared bytes, exact EOF, inode identity, mtime, and ctime. For reused
inodes, the FUSE companion prepares the predicted predecessor with ordinary
writes, not a successful insertion. These are byte and refusal checks,
not full pinned rows. They do not qualify FIEMAP or success on FUSE or
native K7.

## Extended-attribute backup and restore: generic/062

`XattrRestore.v` checks when the pinned `user.*` and `trusted.*` edits
are admitted, distinguishes a present empty value from an absent key,
and proves that a refused edit leaves all attributes on the inode
unchanged. Restoring a physical dump to a rebuilt tree with no selected
attributes recovers the captured values exactly; the same operation on a
populated tree preserves bindings absent from the archive. The logical
view can name a directory child by a symlink path without moving the
symlink's own attributes onto its target.

The extracted schedule covers 108 edits across regular files, directories,
symlinks, FIFOs, and block and character nodes. The two traversal views
match the pin's 28 physical and 30 logical path/name/value bindings. The
mounted companion checked both views, all edit results and exact values,
and restore through `getfattr` and `setfattr` on strict and writeback TideFS
FUSE at `tidefs@acb808a`. A separate restore control picks up empty values
that the pinned row does not leave in its final backup. To run the companion,
pass `--fixture-directory` on a disposable mount to `test_xattr_restore.py`
with the extracted checker and put both attr tools on `PATH`.

This does not qualify the optional `security.*` variant, a full pinned-row
run, native K7, or durability across a cut during restore.

## Alternating insert and collapse: generic/064

`ShiftRoundtrip.v` proves the alternating insert and collapse sequence
restores an arbitrary source prefix and preserves its untouched tail.
For the pinned 100-block fixture, all 100 operations are in range. The
midpoint has 50 logical data runs, and the final image has the original
bytes and EOF. A logical data run is not a FIEMAP record: the separate
pinned record-count check accepts 50 through 53 at the midpoint and
requires the initial and final counts to match.

A 4 KiB ext4 loop reference matched the exact bytes and EOF after every
operation, reported FIEMAP counts of 1, 50, and 1, and passed a read-only
filesystem check on the unmounted midpoint image. On strict and writeback
TideFS FUSE at `tidefs@acb808a`, all 100 shifts and the FIEMAP query returned
`EOPNOTSUPP` on each profile. The companion seeded each modeled predecessor
without relying on a successful earlier shift and verified unchanged
bytes, EOF, inode, block count, mtime, and ctime after each refusal.
These checks do not qualify shift success or FIEMAP on TideFS, native K7,
or a full pinned-row run.

## Nested hardlink and xattr replay: generic/065 and generic/066

`NestedReplay.v` separates a recorded deletion from an unmentioned key.
For an acknowledged edit sequence, replay takes the last recorded binding,
including a deletion, and applying it twice has the same result as applying
it once. Removing one name cannot change the inode bound to another name.
The model computes link counts from names instead of storing a count per
name. It covers the required recovered view, not how the carrier chooses
which updates an `fsync` commits.

On strict and writeback TideFS FUSE at `tidefs@acb808a`, the `065` companion
recovered the nested directory tree after `fsync(mydir)`, `fsync(hello)`,
and an owner `SIGKILL`. All five `foo` names pointed to the original inode
and returned the exact 8 KiB image. Removing the original name left four
working aliases. Both `hello` names returned the exact 64 KiB image, and
cleanup left only the original `hello` with link count one.

For `066`, the first owner kill followed file `fsync` after deleting the
middle attribute. The second followed `fsync` on a separate new file after
deleting the first attribute and adding a hardlink. Both profiles recovered
exact attribute sets; deleted keys returned `ENODATA`, and both aliases
returned the same surviving value and file bytes on the original inode.
Neither companion injects `dm-flakey` faults or qualifies power-loss replay,
native K7, or the full pinned rows.

## Mount and freeze controls: generic/067 and generic/068

`MountControl.v` checks that mount and unmount refusals preserve mount
identity and readable data, and that a valid unmount can follow a refusal.
It also checks that the lookup reply preserves `ENAMETOOLONG` without a
negative cache entry. The FUSE reply planner used to turn that error into
`EIO`, even though the engine rejected the overlong component correctly.

An ext4 loop reference exercised the six rejected mount and unmount
requests for `067` and then unmounted normally. The FUSE companion
checked the three unmount refusals on strict and writeback mounts. Both
`stat` and `umount2` now report `ENAMETOOLONG` for a 256-byte component.
The invalid requests left the mount ID, sentinel inode, and sentinel bytes
unchanged; normal export still worked. The three invalid block-source
mounts were reference tests, not TideFS results.

The `068` model checks that ten successful freeze/thaw cycles return the
mount to the running state. The ext4 reference also verified that writes
wait while frozen and finish after thaw. On each FUSE profile, ten
`FIFREEZE` calls returned `EOPNOTSUPP` and each subsequent `FITHAW` on the
still-running mount returned `EINVAL`. Writers kept making progress. The
writeback companion ran shared writable mmap load; strict direct I/O
refused that mapping with `ENODEV`, so its companion used ordinary writes
instead. The tests do not establish native K7 behavior, a general liveness
proof, or a full pinned-row pass.

## Append records and overlapping reservation: generic/069 and generic/071

`AppendReserve.v` models one inode per writer. A successful append ignores
its supplied position, preserves the old prefix, and extends EOF by the
acknowledged count. Joining two acknowledged batches gives the same record
sequence; a refusal leaves the image unchanged. The extracted checker
requires the expected record count, every integer in order, and EOF with
no trailing bytes. The upstream reader instead accepts early EOF. This
model does not cover two writers appending to the same inode.

The reservation model separates reserved coverage from the readable image.
`KEEP_SIZE` preserves EOF and bytes. A successful allocation inside the
existing reservation can grow EOF without losing the written prefix; the
newly visible interval is zero. For `generic/071` the model checks EOF at 0,
256 KiB and 512 KiB, and the final 256 KiB of `0xaa` followed by 256 KiB of
zeros. This logical model makes no claim about physical block placement
or whether a future write is guaranteed space under exhaustion.

Mounted companions on `tidefs@e852b46` passed on strict and writeback FUSE.
The append companion ran all six upstream writers concurrently with the
pinned counts, verified successful exits and distinct inodes, and checked
every record and exact EOF. The reservation companion used the pinned
allocation and write lengths, exported and mounted the same member again
without a file `fsync`, and checked inode identity, EOF and every byte.
This verifies a clean mount cycle, not power-loss recovery. Native K7 and
the full xfstests row-runner verdicts remain open.

## Xattr identity and file replay after directory sync: generic/070 and generic/073

`XattrDirsync.v` models user attributes by inode, not by pathname. Replacing
an existing name does not transfer its attributes, and an edit to the source
inode cannot change the still-open displaced inode. Refused edits preserve
all attribute tables. The strict and writeback FUSE companions at
`tidefs@fab6be2` tested 360 successful create, replace, and remove calls
per mount, checking values up to 10,000 bytes, a retained empty value, and
`ENODATA` through the held descriptor after removal.

The pinned `generic/070` `fsstress` helpers pass bare `a...` names to
`lsetxattr`. In the fixed-seed, 10,000-operation companion using the row's
frequencies, those calls returned `EOPNOTSUPP` on both profiles; a mounted
ext4 control returned the same error. A successful `fsstress` exit does not
qualify those xattr writes. The separate `user.*` companion tests actual
mutations and does not model the full random workload.

For `generic/073`, the model distinguishes directory and file durability
receipts. A directory receipt does not discard the file's pending bytes or
substitute for a file receipt. The checker requires exactly 8 KiB of
`0xaa` followed by 8 KiB of `0xbb` and exact EOF. On both FUSE profiles at
`tidefs@fab6be2`, the companions renamed `bar`, synced its old parent, then
synced the file with the two writes. The extracted checker passed after
an owner kill on file members and, separately, after unmount with
`dm-flakey` dropping writes on a loop-backed block member. An independent
block write/read control confirmed that the mapper acknowledged but dropped
writes before running the fault scenario. The custom mapper was not the
pinned runner's scratch carrier. Full pinned-row verdicts, real power-loss
qualification, and native K7 remain open.


## Sparse truncation and per-file images: generic/072 and generic/074

`SparseRace.v` models the individual `generic/072` calls on an initially
empty file when truncates succeed. A supported collapse removes the first 16 KiB only if it
ends before EOF. Refusal leaves the file unchanged at that step, not
necessarily across an observation spanning other workers' calls. In any
finite interleaving, the file still reads as zeros. On a carrier that
admits collapse, EOF can be zero or 100 KiB minus up to six 16 KiB
collapses since a grow. Without collapse it can only be zero or 100 KiB.
This is a serialized specification, not a proof of implementation
linearizability, scheduling, or kernel-lock progress.

On an ext4 scratch mount, the bounded companion admitted six consecutive
collapses to 4 KiB and refused the seventh with `EINVAL`. It also saw
both success and `EINVAL` during 500 racing collapse attempts. Strict and
writeback TideFS FUSE each returned `EOPNOTSUPP` for all 500 attempts and
completed all 500 clears. The extracted checker accepted the observed
sizes and the exact quiescent zero image. The pinned FUSE row still
cannot pass its `fcollapse` precheck.

For `generic/074`, the model describes a completed file generation.
Distinct child/file replacements commute. The expected bytes do not
depend on the old image, and skipped blocks read as zeros. In an
alternating-write fixture with an even number of blocks, mapped I/O sets
EOF at the requested size before writing. Positioned I/O instead ends
at the last written block, one block earlier. The model does not cover
intermediate visibility, physical hole allocation, or power loss.

To rerun the companion, invoke `capture_sparse_race.py` with the profile
(`strict`, `writeback`, or `ext4`), a disposable mount, the extracted
`check-sparse-race` binary, the pinned `fstest` helper, and an unused
evidence directory. At 128 KiB
and two rounds per group, it checks that each child reached cleanup and
exited successfully, independently of the helper's parent status check.
A separate fixture starts with nonzero files and checks every byte and
EOF after each generation. Ext4 and writeback passed all five flag groups;
strict passed the two non-mapped groups and returned `ENODEV` for a
shared writable mapping without changing its control file. These are
bounded companions on `tidefs@60a2229c`, not full row verdicts at the
pinned sizes and loop counts or native K7 qualification.


## Sparse extent accounting under mixed I/O: generic/075

`ExtentAccounting.v` models holes, unwritten reservations, pending data,
and materialized data. An admitted range edit changes the counters by
exactly the difference in charges; a refused edit changes neither the
extent view nor the counters. Finalizing accepted data changes no charge.
The model also shows how charging for a silently dropped split can cause
a later release to underflow the reservation counter. It does not model
physical allocation, the kernel page cache, or all `fsx` operations.

The pinned `fsx` helper reproduced `msync` returning `EIO` on writeback
FUSE at `tidefs@c1c2cca`; the same saved operations passed on ext4. The
live allocator silently hit its six-entry inline limit, so an accepted
write could consume a reservation in the counters but leave it unwritten
in the extent map. The allocator now uses the same polymorphic extent
map as commit and reopen. A middle overwrite can promote an inline map
even when only one new entry is requested and two fragments survive.

On the fixed implementation, the saved replay and fixed-seed 1,000- and
10,000-operation writeback runs passed. The writeback runs used `-X` to
compare the entire byte image after every operation. Strict FUSE passed
both counts with `-R -W`; those runs omit mapped I/O and check the helper's
reads and EOF rather than using `-X`. A separate mounted split-and-punch
companion on both profiles verified exact bytes, EOF, and inode identity
after each of two owner kills and reopens. The mounted companions do not
qualify the full pinned row, including its optional preallocation runs,
native K7, or real power-loss recovery.


## Raw member reads during filesystem stress: generic/076

`MemberRead.v` specifies a sequential read of the entire scratch member
while a separate mounted file changes. An accepted trace reaches EOF
at the device capacity, publishes a file generation after successful
`fsync` while part of the device remains unread, and records a reopen.
Raw read transitions cannot change which generation the model expects.
The extracted checker compares the reopened file with the last acknowledged
generation, including EOF. It does not interpret raw member bytes as a
stable snapshot or model all filesystem effects of `fsstress`.

The companion reads a disposable 512 MiB block device through EOF while
two pinned `fsstress` workers each run 2,000 operations at seed `1729`.
It checks terminal worker indices and process exits independently because
the pinned parent does not check worker status. A separate 64 KiB file
is written and synced during the scan and again after the workers finish.
The companion verifies the reopened file's inode and exact last image.
Ext4 passed after unmount and remount. Both TideFS FUSE profiles passed
with a loop-backed device-mapper member, an owner kill, and reopen.
Worker completion does not mean every stress operation succeeded.

To rerun on a disposable formatted and mounted fixture, invoke
`capture_member_read.py capture` with the mount, its owned block device,
the pinned `fsstress` executable, and an unused evidence directory. Reopen
the mount, then invoke `capture_member_read.py verify` with the same mount
path, device, and evidence directory, replacing `fsstress` with the
extracted `check-member-read` binary. The caller must supply the actual
member used by the FUSE owner. This is not a full pinned-row result: the
FUSE runner's scratch label is not a local block device. It does not
qualify native K7 or recovery after power loss.


## Whiteout rename and inode flags: generic/078 and generic/079

The `Rename.v` whiteout model distinguishes replacement on a carrier that
supports whiteouts from refusal on TideFS FUSE. Success moves the original
inode to the destination and leaves a whiteout at the source. Refusal
preserves both names. Missing-source and incompatible-type errors can take
precedence over the flag check; a compatible rename on FUSE returns
`EINVAL`, even when the target directory is nonempty.

The extracted `078` projection matches the pinned expected output. On
ext4, the companion observed 20 replacements and 30 unchanged refusals
across the 50 same-directory and cross-directory cases. Successful cases
left a `(0,0)` character device and moved the original name's exact inode
and contents. Strict and writeback FUSE each refused all 50 cases without
changing the names, identities, or contents. These checks do not model
aliases, permission failures, concurrent mutation, or recovery.

`InodeFlags.v` models one regular file and an actor authorized to change
its flags on supporting carriers. Immutable data cannot be overwritten,
appended, truncated, or unlinked; append-only data retains its prefix.
Unsupported flag ioctls and denied mutations preserve the modeled file.
The model does not cover directory flags, ACLs, caller authorization,
pre-existing writable mappings, or recovery.

The pinned `t_immutable` helper passed all four root and non-root checks
on ext4. The extracted companion also verified the flag transitions,
mutation responses, and exact file images. Strict and writeback FUSE
both refused `FS_IOC_GETFLAGS` and `FS_IOC_SETFLAGS` with `EOPNOTSUPP` and
left the file unchanged. The ordinary append and unlink controls passed
on both after the failed flag requests. The daemon's internal mutation
guards do not expose this ioctl interface. Full mounted support requires
an authorized, durable flag-setting path and enforcement after reopen
across all mutation paths. Neither FUSE row passes its prerequisite;
native K7 remains unqualified.


## Mapped-write timestamps: generic/080

`MappedTime.v` checks a read and a subsequent store through one shared
writable mapping on an otherwise idle file. The read preserves the bytes,
EOF, inode identity, `mtime`, and `ctime`. The store must replace the exact
4 KiB image and advance both timestamps across an integral-second boundary
without changing EOF or identity. A refused mapping preserves the same
observations. The checks do not model real-time clock changes, timestamp
updates from concurrent actors, or persistence after a crash.

The unmodified pinned `generic/080` row passed on writeback FUSE. Strict
FUSE ran the row and failed both timestamp assertions because it refused
the shared writable mapping with `ENODEV`. The generic FUSE exclusion
remains in place for runs that do not select a profile. This is not a
native K7 result.

To check the operations independently, run `capture_mapped_time.py` with
`strict`, `writeback`, or `ext4`, a disposable mount, and the extracted
`check-mapped-time` binary. The companion checks all bytes and timestamps
after the mapped read and again immediately after unmapping, without
another sync to generate timestamp work. Writeback and ext4 passed the
positive check; strict passed the unchanged refusal check.


## ACL inheritance and zero truncate: generic/077

The pinned row copies a tree twice into a sized scratch filesystem with a
named-user default ACL. It does not check the copy exit codes. The generic
sized-format helper does not create that scratch filesystem on TideFS FUSE;
the checks below are companions, not a pass of the pinned row. Native K7
was not run.

`MetadataRecovery.v` checks the inherited access ACL for the fixture's
requested file and directory modes. Only the directory also inherits the
default ACL. A successful zero truncate changes EOF but preserves the
observed inode, mode, ACL and user xattr, including after a durable reopen.
The model does not cover privilege-bit stripping, allocator progress or a
crash during sync.

The companion reached `ENOSPC` on 256 MiB scratch media, then checked
`truncate(0)`, `O_TRUNC`, and `O_TRUNC` on an already empty file. On both
FUSE profiles, the old truncate path removed xattrs. The corrected path
preserved them through file and directory syncs and a fresh mount after
killing the owner. The ext4 reference passed after a clean remount.

A separate two-pass copy exposed a remaining space-reuse failure. On both
FUSE profiles the first pass populated 61 complete 4 MiB files, and the
second pass truncated all destination files but could not write any of
those bytes back (`ENOSPC`). The ACL fix does not address this. Ext4
preserved all 54 full files through the same two-pass companion despite
returning `ENOSPC` on each pass.
The [installed FUSE copy-and-reopen companion](../../validation/fuse-full-copy-reuse/README.md)
uses different source bytes for the second pass and rejects any shortened
file. It also checks the inherited ACLs and guard bytes before and after
owner loss. This test remains a reproduction until both profiles pass.


## Device-mapper snapshot overflow: generic/081

`SnapshotOverflow.v` models one writable device-mapper snapshot with
an explicit usable copy budget. A write to new chunks within budget
succeeds; an overflow invalidates the snapshot, and reads and writes to
the invalid snapshot return `EIO`. The model does not promise atomicity
of the overflowing request or describe a TideFS dataset snapshot.

The unmodified pinned row passed on ext4 with both a loop scratch device
and an ordinary 384 MiB TideFS named ublk scratch volume. On each, ext4
accepted the buffered 5 MiB write and returned `EIO` on `fsync` when the
4 MiB LVM snapshot overflowed. The row checks for kernel diagnostics;
it does not require the write or sync to succeed. Neither run qualifies
an ordinary TideFS FUSE mount or native K7 as the tested filesystem.

A separate direct-I/O companion used a 256 MiB origin and a 4 MiB copy
area on each scratch carrier. It read back the initial 2 MiB snapshot
write, observed `Invalid` and `EIO` on the overflow and the next read,
and verified that the origin digest and guard bytes did not change. The
extracted checker distinguishes these observations from an immediate
failure, false success, or changed origin. Neither run tests a crash or
a remount after overflow.
