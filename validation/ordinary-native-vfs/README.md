# Ordinary native VFS root admission

Run this fixture with a packaged TideFS CLI, its Linux kernel with built-in
FUSE, the matching TideFS VFS module, and a static BusyBox:

```sh
python3 validation/ordinary-native-vfs/run.py "$PWD" "$cli" "$kernel" \
  "$vfs" "$busybox" "$scratch" "$evidence"
```

To run only the selected ingest-reclaim refusal boundary, include the
matching `b3sum` executable in `PATH` and append
`--ingest-reclaim-refusal-only`. This focused mode creates an ordinary
checkpoint through the native writer, verifies its unmarked control, and
then checks read-only and range-write import refusal for both mixed selector
orders, one surviving reclaim selector, and a settled reclaim pair.

Pass the matching `tidefs_block_kmod.ko` as a final argument to test native
block publication on the same filesystem and volume member. The fixture
stops the VM after two acknowledged direct writes and flushes, then checks
both blocks, the adjacent zero block, and unchanged native filesystem bytes
on a cold boot. In a separate run it stops the VM after an injected lower
write failure. It
checks that the new root and witness reached disk but neither normal
selector advanced. Native VFS and block must then read the exact selected
predecessor without changing the member; native write admission must
refuse. Damage to the staged root must not affect those reads. Damage to
the selected root must make both native carriers refuse. Both must also
refuse if all selectors name the old root and the newer append lacks its
prepared witness.

Use new, empty scratch and evidence directories on a QA host with KVM,
`cc` with static linking, `cpio`, and `gzip`. The fixture creates a separate 96 MiB disposable member for each case and boots guests without a network device.
The guest disallows writes to held block devices so the test can check
exclusive custody.

The first boot uses FUSE to create and export a named filesystem and a
block volume. The next boot uses native `fsopen`: it rejects missing,
text, unsealed, and wrong keys, a writable mount request, a live writer,
an absent name, and a volume name. With the correct sealed key, it
mounts the filesystem read-only, checks the directory entries and file
metadata, and reads the full file and a nonzero-offset range. The mount
refuses writes and a writable remount, and keeps out a raw writer even
after the mount input descriptors close. Unmount leaves the member
unchanged.

For the inline directory, six separate boots each damage one selected
record: the superblock, manifest, inode, directory, file layout, or content
chunk. For the indexed directory, FUSE creates 161 names and native VFS
lists them and checks names across the directory. Separate boots damage a
selected branch and a selected leaf of that directory. Each damaged image
must refuse the mount without changing the member. The fixture restores
the bytes between boots. A final boot for each layout reopens that member
through FUSE and checks the names, file bytes and modes.

Pass `--read-only-admission-only` to run the clean admission, custody,
selected-record damage, and FUSE handback checks without the write and
recovery suite. Run `--live-read-damage-only` separately for damage after
a mount has already succeeded.

Pass `--symlink-only` to run the ordinary symbolic link handoff on a
128 MiB disposable member. Cold native VFS and FUSE reads check exact
link targets including short `readlink` buffers, nofollow metadata,
relative resolution and a dangling target. Native also checks `DT_LNK`.
Both native admission modes must refuse a damaged target without changing
the member. A first-write failure checks that a fenced native mount no
longer serves a target through a previously open nofollow handle.

The successful write arm updates an existing regular file twice with
`O_SYNC`, then calls `fsync`. A second process checks the relative link
while the writer works. The harness kills QEMU only after the stable
update and link checks, before unmount. Cold native and FUSE opens must
both find the updated file, exact targets and original inode numbers.
The same option also exercises native `symlinkat` on a separate 96 MiB
member. The inline-directory case resolves a relative target; the indexed
case preserves all 4,095 bytes of a target that starts with a non-UTF-8
byte. The tests check duplicate and invalid names and targets, nofollow
metadata, `DT_LNK`, and `readlinkat` through an open nofollow handle.
Native VFS and FUSE read the same inode and target after an acknowledged
VM cut. With a fault at the first normal selector, the cold read-only
mount still sees the predecessor. Writable recovery seals only the exact
prepared graph and refuses a damaged target without altering the member.
A separate media copy with one new normal selector tests that exact
prefix; it is not evidence that the I/O fault produced the prefix.
Native hard-linking, unlink, rename and replace of symlinks are not
covered by this creation fixture.

Pass `--symlink-unlink-only` to remove the last name of a FUSE-created
symlink containing non-UTF-8 target bytes. An open `O_PATH | O_NOFOLLOW`
handle must keep the original inode and return the exact bytes with link
count zero. The VM cut occurs while that handle is still open. Cold
native VFS and FUSE must both see the name gone and the neighbors intact.
The first-normal fault must fence the mounted writer and leave the old
graph readable. Writable recovery seals the exact prepared unlink, but
must refuse a damaged parent table without any member change. A separate
copy with a constructed one-normal prefix checks that recovery boundary.

Pass `--explicit-times-only` to compare live, cold native and cold FUSE
regular-file timestamps on the same signed member. The fixture checks
explicit signed nanoseconds, NOW, OMIT, permissions and range overflow;
it cuts the VM after an acknowledged timestamp update and separately
faults the first normal selector. It verifies exact writable recovery and
refusal of a damaged staged inode without changing the member.

## Zero-length native truncation

On December 19, 2026, the exact `24b0c6360` package and pinned Linux 7.3.8
ran a 32-boot comparison with ext4. Native VFS refused `open(O_TRUNC)`,
`ftruncate` to zero, unaligned shrink, extension, shrink then extension, and
pathname shrink with `EOPNOTSUPP`. The member was byte-for-byte unchanged;
cold native VFS and read-only FUSE saw the old 8,192 bytes. Ext4 completed
all six and reopened after an abrupt VM stop following file and directory
sync. The held inode and unrelated data were checked on both filesystems.
VM102 retained `native-file-length-24b0c6360-baseline.rdn59h`, ledger
`323f309b13cc772b1b06091c668f7f63dd74d55544b428dd295ea758f067294d`.

Pass `--truncate-zero-only` to run the correction test on the clean native
writer. It truncates the same inode through `open(O_TRUNC)` with read-write
and read-only access modes, `ftruncate`, and pathname `truncate`. It
checks a held descriptor and second name, inode identity and birth, file
position, ownership, permissions, timestamps and unrelated file bytes.
After an acknowledged truncation, both cold readers must see EOF. After
failure of the first normal selector, the live writer must fence, cold
native VFS must see the old bytes without writing, and writable recovery
must select the exact staged empty file. After a repeat truncate on an
empty file and a short refill, native VFS and read-only FUSE must see
only the new bytes. The cut is an abrupt VM stop before unmount, not an
electrical power cut.

This path removes the selected content layout, chunk and allocation-map
edges without freeing their raw records or reallocating the inode. It
currently requires an inline manifest, admitted exclusive content
accounting and no pending write range. It does not qualify nonzero size
changes, resize with snapshots, or performance.


The test-only module on the `24b0c6360` QA installation passed 143 boots
with the repository runner: 37 truncation, 12 explicit-times, 22 sync-growth,
10 full-sync and 62 overwrite-fault. VM102 retained
`native-file-truncate-regression.Dz6cg5`, ledger
`b6830062eb3057fa10b3d35cb5fb29fcc1ad4d88162c44771f1e88a2ca04fb8d`.
The local namespace checker audited 278 closed theorems, including eight
new resize model theorems, and matched the generated namespace expressions
(`native-file-length-source-proof.dljPYd`, ledger
`c42214ab36ede422f6ac6080703b0a40d0886ebe028272e4996b3580cb4e647a`).
The model assumes admitted range writes already projected; it does not
establish product support for resizing over pending writes.

## Nonzero native shrink

The exact `c456a3132` install refused aligned pathname `truncate` and
unaligned `ftruncate` on a native-grown file, leaving the member unchanged
(5 boots, `c456a3132-native-shrink-baseline.JUpEdf`, ledger
`266fcf6a309e96170f795030e5c312f5339f14a0fed3f95482361a13657829af`).

Use `--shrink-only` on the correction. It shrinks a native-grown four-chunk
file through a pathname alias or a held file descriptor. It checks the full
retained prefix and exact EOF, the original inode, descriptor offset and
birth, a separate guard file, and the result of a distinct refill. It
faults the first normal selector, checks the unchanged cold predecessor,
then verifies writable repair and cold native and read-only FUSE handback.
The aligned cut stages no data payload, and the unaligned cut stages
one 317-byte boundary payload. Both keep the original first chunk and its
raw location. The fixture scans only its own records; the mounted readers
verify the selected view.

The native candidate module on the `c456a3132` QA runtime passed 82 boots
(23 shrink, 37 zero truncate, 22 append growth), ledger
`a6b6b3406a0908b400b9424b78c4dfb4001574fa5a02b338734377fe30d58552`.
The stricter payload census independently repeated all 23 shrink boots,
ledger `622e28a37ea881a41600faa8e775adb2e7d5870163c3ccd88205e24434605124`.
The namespace check audited 280 closed theorems and matched the generated
expressions, ledger `362cf2f12be2c5a3a33f14203530e83e13392ec853c8dfec497ce5fc38bef00d`.

The path requires a clean dense file on the ordinary native writer, with
exclusive selected allocation rows and an inline root manifest. This is
not sparse resize, pending-range resize, physical power loss or a
performance result.

## Sparse native extension

The exact `5d9184b16` install refused aligned pathname `truncate`,
unaligned `ftruncate`, and extension after shrinking a native-grown file.
All three refusals left the member unchanged (9 boots,
`5d9184b16-native-extend-baseline.Dan1q8`, checks
`f80ab92fabff600d7918c1c059a9e7e08b27e5f4a2f2d8117719df6ebebde599`).

Use `--extend-only` to exercise those three paths and extension ending
inside the old partial chunk. The fixture checks live aliases and held
descriptors, exact bytes and EOF, blocks, and cold native and FUSE readback.
It faults the first normal selector, verifies the read-only predecessor,
then verifies repair and the cold successor. All full prefix objects keep
their locations. Aligned extension writes no payload; unaligned extension
pads one boundary chunk; no whole-hole chunk is allocated. Re-extension
after shrinking does not recover the removed bytes.

The candidate module passed 180 boots on the installed `5d9184b16` QA
runtime (36 extension, 23 shrink, 37 zero truncate, 22 append growth and
62 overwrite faults), `native-file-extension-regression.B16VUc`, checks
`81e1cf76c3830be5966d34c1309deee4050467eb2ab889bad880e93330e2ac74`.
The namespace check audited 282 closed theorems and matched the generated
expressions, `native-file-extension-proof.dRkffz`, checks
`681dfd87c9ff0d47f7e7e142795ee5b775c74539b1faa538893a6cd6a69a010a`.
The tested scope is a clean, nonempty dense predecessor on the ordinary
native writer. The test does not qualify subsequent sparse writes or
resizes, pending ranges, physical power loss or performance.

## Native sparse write baseline (`generic/014`)

On December 20, 2026, `d6cc9c28e` ran the pinned xfstests row at
`63a29724a85f1999e49bf0a9bf0d22643b6116e5` on Linux 7.3.8, with a
fresh 2 GiB virtio member per arm. The native arm used the exact installed
QA runtime. Ext4's upstream `check generic/014` exited 0 and reported a
pass. TideFS failed the row: `xfs_io`'s 50 KiB `pwrite` probe and the first
`truncfile` write both reported `Operation not supported`. The runner
adapts the `none` mount source; it does not supply a TideFS fsck.

In a separate seeded one-iteration diagnostic (`74185`), both arms opened
and sought to byte 9,811,781. Ext4 wrote 512 bytes and then truncated to
4,908,378. TideFS rejected the 512-byte write with `EOPNOTSUPP` and never
reached the resize. The ext4 helper printed a progress dot immediately
before the seeded status, so the wrapper's anchored parser missed that
status and returned 1; the raw console confirms the ext4 row, helper,
sync and unmount completed. Retained VM102 checks:
`d6cc9c28e-installed-generic014-retry.yJHQfa`, SHA-256
`cf39d890ead7738eb760653c1fd618e2fab9c77e202971c18f29c26078962364`.
This comparison identifies a missing write, not a performance result.

For the first correction, generate only the grains intersecting the
accepted write from an empty predecessor. Within those grains, the
verified predecessor bytes are zeros; whole gaps have no rows. The
current layout materializes from the start of a touched grain, so
charge the stored prefix and payload, not the distant logical EOF.
Preserve the inode, aliases, and the Linux-resolved write offset. Use the
current mutation ordering and reserve exact staging before publishing;
apply the same replan in prepared recovery. Keep out-of-EOF writes out
of the existing data-only overwrite prefix. Admission of subsequent
sparse predecessors, page/manifest scaling and a faster mixed-range
format are separate work. The mounted check must read the hole and
payload and verify allocation, writable repair, and cold native and
FUSE views. A row pass still requires the full upstream sequence.

### First sparse write candidate

The correction at `bd8ba93ecd6aa2869d82cf89f9e3e6f797fb7190` was tested with an offline-built VFS
module and the otherwise exact `d6cc9c28e` software and Linux 7.3.8.
Nine stock controls verified refusal with byte-unchanged members. The
candidate passed 217 boots: 27 first-write, 36 extension, 23 shrink,
37 zero truncate, 22 append growth, 10 full sync, and 62 overwrite
faults. The 27 first-write boots include short and 50 KiB writes beyond
EOF and a 128 KiB write straddling a grain; each checks one publication,
first-selector failure and repair, byte-exact holes and data, identity,
allocation and cold native and FUSE readback. The 512-byte seeded write
stored 112,965 bytes including padding, without materializing earlier
whole grains. The proof check audited 285 closed theorems and matched the
generated namespace expressions. This is not exact installed evidence
for the corrected source or a small-write performance result.

The matched pinned row still fails. On the candidate, the 50 KiB probe
no longer reports an error, and the separate seed `74185` writes all
512 bytes at offset 9,811,781; `ftruncate(4908378)` then returns
`EOPNOTSUPP`. Ext4 passes the row and both seeded calls. This isolates
sparse resize as the next failure, not a row pass or a timing comparison.

| VM102 retained result | Checks SHA-256 |
| --- | --- |
| Candidate build (`native-sparse-first-accounting-build.Eh7CKD`) | `4fd08b5c4e26dce797aa161f20b29f4266da395a4b758128a616b826c8354139` |
| Mounted controls and candidate (`native-sparse-first-regression-current.xXeBTw`) | `22c0e583d0fd2eafc2989310b3b91a56037e505846cde364eeeb3e00d4683381` |
| Matched pinned row (`native-sparse-first-generic014-fixed.iCOYwn`) | `c2df98a6410aba7297b74a2efb39a0d2d6f2244c36f8080df10887f219cc4bb5` |

The first candidate rejected a valid seek because its allocation delta
used the seek position as the old size. After correction a historical
growth test still expected that empty-file write to fail; the updated
test retains the nonempty-file refusal. The first matched rerun wrapper
stopped before boot due to a relative checksum path. The final row used
the same candidate module as the 217 successful boots.

### Resize a selected native sparse file

The [installed `7ae7a29a1` row](../offline-transfer/README.md#installed-first-native-sparse-write-on-7ae7a29a1)
first fails when shrinking a file whose first write landed beyond EOF.
Two focused stock controls, cutting inside a hole and inside a stored
row, returned `EOPNOTSUPP` and left the member byte-for-byte unchanged.
The focused successor tests seed through the native writer and check:

| Operation | Exact selected result |
| --- | --- |
| Seed `74185`'s unaligned cut at 4,908,378 | No data rows or new payload; both aliases read zeros up to the new EOF. |
| Cut at 7 grains + 317 bytes through the second selected row | Retain the full row at index 6 with the same object and physical position; stage only the 317-byte prefix at index 7. |
| Extend the resulting all-hole file by 4 grains + 17 bytes | Keep a selected zero-row layout and extent map; no data payload. |

The 27 candidate boots cover successful selection and the first selector
error, fencing, an unchanged read-only predecessor, exact writable repair,
and native and FUSE cold handback. They check bytes, aliases, birth time,
file position and a neighboring inode. The module was substituted into the
otherwise exact `7ae7a29a1` CLI/kernel runtime; the boots are not evidence
for an exact installed sparse-resize revision. The source audit checked
289 closed theorems; it models row projection and allocation, not kernel,
member, or physical-power semantics.

The pinned row on that candidate still fails. The separate seed `74185`
now completes both `write(512)` and `ftruncate(4908378)`, but the upstream
row reports `write: Operation not supported` with seed `1797735143`. Ext4
passes the row. Replaying that exact seed shows the first 512-byte write
at 245,400,011 and the following cut to 166,321,601 both succeed. The
next `write(512)` at 53,220,604, inside the resulting all-hole file,
returns `EOPNOTSUPP`; ext4 completes all 10,000 iterations. Both guests
sync and unmount cleanly. The candidate also passed all 229 prior native
VFS boots. These results do not qualify a performance claim.

| VM102 retained result | Checks SHA-256 |
| --- | --- |
| Unchanged installed baseline (`native-sparse-resize-installed-baseline.ftuCiJ`) | `7a0b369cbd4d6ecf8c9809b9b29225091314193a1b54a55724ff2f9c87c7b764` |
| Resize build (`native-sparse-resize-build-retry.d1MsMK`) | `a872614431844b57e9d0beb3130e0e4a59a5bd6419a5cda720f3ec61429fb36d` |
| Resize model (`native-sparse-resize-model.67DL2n`) | `81eef4a1d8bbaa7bc90b9fa7b7ed4ddf1cacf25d98ff5d37fb3bc912ad231383` |
| Focused candidate (`native-sparse-resize-regression-wrapper-retry.NSeVmM`) | `bfd50fa698270f318a7bb779c90b804aaff15d8770aa75015035f729da0150b2` |
| Matched pinned row (`native-sparse-resize-generic014.iukPun`) | `08c97ca3dcc380f93b0f211cec3412a1d39ba8df536fc90e3ceeb71bb6667eec` |
| Matched failing seed (`native-sparse-resize-row-seed.1w8ppc`) | `d542b14ad230df551f70d8c426e0aa837bbe7d65c9a21ddaf85ad0adaf1b2c33` |
| Prior native regressions (`native-sparse-resize-prior-regression.KLiOFc`) | `8cdfbe47b78fb21e1b7bc974f63ca2ababa6b8a2b651def45de5a37ce0312629` |

The first build refused an unused initialization under warnings-as-errors.
The first candidate runner stopped before boot on a relative path to the
candidate base. Both failures are retained; all mounted candidate results
above came from the corrected wrapper and offline-built module.

### Write into a selected native all-hole file

The [installed `cd2bde38f` replay](../offline-transfer/README.md#installed-native-sparse-resize-on-cd2bde38f)
refused the second write inside a nonzero-length, zero-row file. The
three-boot stock control refused that operation without changing the
member. The candidate passed 27 focused boots: the same 512-byte write
stored one 131,072-byte grain, the tiny all-zero crossing stored exactly
two grains, and the extending write stored one 157-byte tail. Both
aliases and the held file retained their identity; bytes outside the
write stayed zero. The first selector error fenced the live owner and
left the old read-only view, then writable repair and cold native and
FUSE reads confirmed the selected result. Another 256 native boots
covered earlier behavior. These runs used the installed `cd2bde38f`
CLI and kernel with only the native VFS module substituted. The source
audit checked 293 closed theorems; it is not a mounted recovery proof.

In the pinned `generic/014` replay of seed `1797735143`, the candidate
completed the previously failing 512-byte write at 53,220,604, then
extended EOF to 216,295,916. The following 512-byte write at 210,879,314
failed with `EOPNOTSUPP`: it targets a disjoint hole in a file that now
has a backed extent. Ext4 passed the unmodified upstream row and the
10,000-iteration replay. Both guests synced and unmounted cleanly.
The TideFS upstream row still fails; these results establish no timing.

| VM102 retained result | Checks SHA-256 |
| --- | --- |
| Build (`native-all-hole-write-build-retry.QvV1Xt`) | `307597dd083b24f66882debfb1ef0d2bb105a644b53ab25b7f35e13454d6688d` |
| Candidate VFS module | `4039acf7e5ad4214cf77d5ee0951e45294fbc361027155ed8120b178c0c25791` |
| Stock and focused candidate (`native-all-hole-write-regression-retry.JWQdln`) | `afb92d2122d9d97980d012cfc08e66fc3b9667908e93bfa526e201503a57eaed` |
| Prior native regressions (`native-all-hole-write-prior-regression.uNRLdT`) | `5bc9691a10ffd6ac4b5a97263d1d6df971ca919b2b54914380b3015e07536a91` |
| Pinned `generic/014` (`native-all-hole-write-generic014-retry.emX3Xp`) | `d96435f81ec74c2f5f24e07a195eb89c420154d4c7b029b33af4e3058509f58c` |
| Source audit (`native-all-hole-write-model.U6r4IK`) | `14fe41783dd3dd883695d441209031f54d83ffa8c2dfb59206698c2b71796658` |

The initial offline module build stopped at an ambiguous trait method;
no guest booted. The retry explicitly selected the iterator method.
No physical power cut or independent release provenance was tested.

## Native creation and growth

The native creation trial runs `mkdir` and `open(O_CREAT | O_TRUNC)` for
absent names on the live named inline mount. It checks the applied umask,
parent link count and timestamps, duplicate and non-UTF-8 name refusal, and
the retained sibling. The regular file has one link, zero length and blocks,
and immediate EOF. Both native VFS and FUSE must reopen the same inode
after the VM stops. A lower selector write error must fence the live mount;
cold read-only access must still see the old graph. Damaging the staged
parent table must make writable recovery refuse without changing media. A
separate copy advances only the first normal selector to test recovery at
that exact prefix; the test does not claim the lower write fault produced it.

The buffered growth trial uses ordinary descriptors on native VFS to write
an empty file and then extend it without reopening for append. It checks
size and EOF through the same file descriptor and refuses a positioned
write beyond EOF. After a VM cut, native VFS and FUSE must read exactly the
expected bytes. Both attempts also run with an injected selector write
error. The trial checks old read-only visibility, writable recovery, and
refusal of a damaged staged chunk without changing the member. A separate
copy tests a single advanced normal selector.

A third case writes across two unallocated grains and hard-links that file
into another directory. FUSE and native VFS check read lengths, file and
hole bytes, EOF, and identity through both names. After damaging the last
present chunk, the fixture verifies that native VFS refuses the mount
rather than treating the chunk as another hole. FUSE repeats the checks
after the fixture restores the chunk.

Run `--live-read-damage-only` to isolate the clean read-only reread check.
After mounting and reading a file, QEMU's host changes one byte of its
selected chunk on a disposable member. The guest drops clean page-cache
entries, then must fail the next read with `EUCLEAN` without copying
bytes. The host checks that the read changed nothing, restores the byte,
and boots again to verify the original file.

The inline case also exercises the independent kernel owner. With the
module loaded and the original FUSE owner stopped on a clean singleton
block device, the fixture uses these commands (with the existing root
authentication key configured for the mount):

```sh
tidefsctl pool import nativeqa --owner kernel --read-only --no-mount --devices /dev/vda
tidefsctl filesystem mount nativeqa/home /native --owner kernel --read-only
umount /native
tidefsctl pool export nativeqa --owner kernel
```

The fixture repeats the mount and unmount under the same kernel owner,
checks that import and raw write opens cannot bypass its custody, and
requires export to fail while a mount is live. It compares all member
bytes after successful export. Unsupported options fail without starting
a userspace owner.

Append `--owner-output-only` to run the kernel Pool import, filesystem
mount, and Pool export checks without the full matrix. With stdout
redirected to `/dev/full`, text and JSON commands must exit 1 and report
the confirmed operation on stderr, without panicking. Import must still
hold the member. A successful read-only mount must remain attached and
return the exact file. Export must release the member and prevent another
mount without import. The fixture also checks the normal text and JSON
reports, the existing owner refusal cases, and unchanged member bytes.

The write case uses `--range-writes` instead of `--read-only` on native
import and mount. It allows up to 32 `O_DSYNC` overwrites, each at most
4 KiB and within an existing extent. It does not cover durable metadata
or full `fsync`. A fresh native mount checks the selected range intents
and reads their data without changing the member. A writable mount can
continue at the first unpublished slot but cannot reclaim the log. To
fold the pending intents, export and import with the FUSE owner.

The fixture checks clean handoff, remount at capacity, and VM kill after
acknowledgment. QEMU `blkdebug` rejects the first lower write, the first
head write, or the second head write. A fault fences the mounted writer
and prevents remount under the same kernel import. After a VM kill,
separate copies check FUSE recovery and writable native recovery. In the
native copy, a replacement write takes the abandoned slot without
modifying the preceding raw log. Both native and FUSE read the expected
bytes after a second VM kill.

The fixture covers uncompressed content, inline transaction manifests,
and both directory layouts. It does not qualify full native POSIX,
performance, or physical power loss.

The metadata-sync case writes two overlapping ranges in a small existing
file, then calls `fsync` on a second open descriptor before the VM cut.
The cold native and FUSE mounts must recover the exact bytes and the last
write's nanosecond mtime and ctime. With an error on the first normal
selector after the witness write, the live owner must fence both sync
forms and further I/O. A cold read-only boot must leave the member intact
and report the old committed timestamps; a fresh writable owner must
repair the prepared checkpoint and recover the new timestamps.

## Offline package with the checked successor index

The unchanged runner passed 258 guest boots on the [offline install of
`tidefs/tidefs@fea336e2`](../offline-transfer/README.md#offline-verified-fea336e2).
It used the receiver's Linux `7.3.8` kernel, CLI and both native modules.
The run exercised native namespace and block publications, refusal on
faulted or damaged state, and exact cold readback through native and FUSE.
The console manifest SHA-256 is `a622eea99355b537db23f890b25492961e02df610828005724bfbf497e648687`.

Rocq 9.0.1 rechecked [`NativeSuccessorHandoff.v`](../../proofs/local-namespace/NativeSuccessorHandoff.v)
before the run. The model requires identical bindings from the confirmed
publisher index and cold discovery. It does not verify the Linux I/O path.
This run predates native frontier retention in `tidefs/tidefs@ddb0e6d3`.
It does not qualify performance or physical power loss.

## Offline package with native frontier retention

A targeted run on the [offline install of `tidefs/tidefs@5a234a43`](../offline-transfer/README.md#offline-verified-5a234a43)
passed eight guest boots on packaged Linux `7.3.8`. After an acknowledged
native directory creation, the fixture damaged the selected receipt and
span separately. The next edit returned `EUCLEAN`, and a second edit
returned `EIO`. The backing member matched its pre-damage SHA-256 after
restoring the injected byte. Native and FUSE both reopened the acknowledged
name without either refused name. The console manifest is `6949317005ce93dea39877d218267f76c790254049a5272985ebe1db986f2a01`.

Rocq 9.0.1 rechecked [`NativeRetainedFrontier.v`](../../proofs/local-namespace/NativeRetainedFrontier.v)
before the run. The two damage cases used the unchanged fixture with only
its outer case list restricted. This result is not a full native run or a
performance qualification.

### VM cut signal

The runner captures guest cut markers on a second serial port. Kernel logs
and command output stay on the main console. Before a fault-injected cut,
the guest also waits for and records the expected device I/O error. That
keeps a delayed kernel message from splitting the cut marker or disappearing
when the host stops QEMU.

The full 264-boot suite passed with this harness and the two native modules
built from `tidefs/tidefs@efba223d7`, using the Linux 7.3.8 fixture kernel and
its earlier fixture CLI. Before the harness change, kernel output split the
partial-fold cut marker and the run stopped without making that cut. The
rerun reached the same fault and verified the selector state and cold
readback. Evidence manifest SHA-256:
`fc2269b87f8fb149b3ae13a3fbd03bde5af0cae8934f664b26d3ff3a2753f92a`.
This is VM recovery evidence, not an installed-package or physical-power gate.

## Installed extending-write control on `fbded6dfa`

The QA-signed `fbded6dfa393787dd268101e0c252ef658f4fcef` package was
installed into an empty disconnected guest store. The existing
`--sync-growth-only` row used its installed native VFS module and FUSE CLI,
and the fixture from that exact tree. On both an empty file and a file with
a short tail after two full chunks, the acknowledged native `O_SYNC`
append returned the expected bytes and size. After a QEMU cut both
readers returned the exact full file and the same mtime and ctime as at
acknowledgement.

A separate copy for each file failed the first normal-selector write with
injected EIO. Same-mount reopen refused; the two intact normal selectors
still exposed the old file. Writable native repair selected the verified
prepared successor, and both cold readers returned the expected new file
with identical timestamps. This exercises the current one-root-per-growth
path. It does not test a deferred append fold, physical power loss or a
performance improvement.

Guest checks SHA-256:
`6d3656103fd6abbf88ba956d0e0ef5d2cc2865ac475087ad6f1fde2cab8f7abd`.

## Read-only trial of the selected EOF prefix

A development build based on `a93e833cf9` tested a separate append entry
without enabling append writes. The trial initially failed at both raw
prefix verifiers: they accepted only the 101-byte overwrite entry. The
trial used the same exact-width predicate in both verifiers for the old
101-byte and new 117-byte entries. It did not weaken record authentication,
selector checks, or the mount's clean-export guard.

The fixture first created and cleanly exported two 128 MiB singleton Pools
through `tidefsctl`. Both base files were checked through a native cold
mount. Then a test-only producer on copies of those images selected two
real raw payload/entry/head triples with the existing selector. The
payloads added 4,096 and 173 bytes to either an empty file or 131,079
existing bytes (one full chunk and a short tail).

Across 16 fresh Linux 7.3.8 KVM boots, native VFS and host FUSE mounted
read-only and returned exactly 4,269 and 135,348 bytes, respectively for
the two base files. Each pair agreed on mtime, ctime, 512-byte block count,
and EOF. Both ran the same byte, stat and EOF checks. Each carrier also
imported all six negative images but refused to mount the dataset: wrong
inode birth, a gap at the next start, wrong payload checksum, wrong root
identity, wrong length or a timestamp older than the preceding entry.
All raw member SHA-256 values matched before and after each boot.

A separate 22-boot cut matrix used exact selector copies emitted after
one and two staged appends, rather than recalculating the selectors. Both
carriers returned the first write with the old normals, including with a
new witness, and returned both writes with one new normal and its witness.
Both refused all five defects in the selected second write (payload header,
body, or footer, entry header, and head body). But with the same damage
outside the selection, native import refused all three framing faults
(payload header or footer, or entry header); FUSE returned only the first
write. The successful reads and all ten checked damage refusals left the
raw member unchanged. The native suffix refusals fail this matrix; the
fixture does not attempt mutable repair. This is an injected raw-media
countercheck, not a physical power cut. Cut evidence manifest SHA-256:
`29e72aba88954d968bde81a769c41ad22ae7d73eedc7223482eca5aed5e668bc`.

This private trial predates the shared reader below. It establishes
neither a bounded writable fold nor recovery in a partly written selector
or root transition. The next cut checks must distinguish a damaged
unselected suffix from a damaged selected frame, then verify the exact
covered successor before clearing the prefix. The test producer is not a
product writer. This run does not measure performance or cut physical power.

Guest mounted evidence manifest SHA-256:
`ea5bb91591482782c09fbdc8613e0e021cf15a83f604ad0e39c0970a3e6ec7fb`.
The fixture inputs and native build manifests are
`583bcee2247ce735c59143c1f6a8b3ef21292835abc8f73ed3477b59ddfdd863` and
`deb72d9308e30d04d6d5b1a53103dc366a03f4639a718b297ae241d4381c2d1c`.

## Repair a witnessed overwrite

Pass `--overwrite-faults-only` to run the ordinary overwrite cuts on a
fresh member. In the two-write cut, the first write returned; the second
left a valid successor witness but both normals still select the first
write. Damage the staged data header, data footer or entry header on
separate copies. Read-only native VFS and FUSE must see the acknowledged
first write without changing the member. The native writer must resume
and acknowledge a distinct replacement, readable by both carriers after
another VM cut. The same fixture checks the writable FUSE predecessor.

Fail the stop write and then, on a fresh copy, fail the witness write.
The first failure must leave the entire member unchanged. The second
must leave exactly the 96-byte zero stop and the original witness.
Both must permit a retry with a surviving witness, through either native
VFS or FUSE. At the FUSE witness-write failure, compare the whole member
between the two Pool labels: writable Pool import can update lifecycle
labels before filesystem attachment. A synthetic torn witness after the
durable stop must preserve both read-only views. Native
Pool custody alone must not write. An authenticated writable mount must
restore only the witness, verified by a full-member comparison after
cutting the VM before a new file write. Failure of that write leaves the
image unchanged; retry can acknowledge a replacement. With no zero at
the exact selected end, native writable admission still refuses, even
if a later stop is intact. Damage to an acknowledged frame must still
cause native refusal without any write.
These are VM fault injections, not physical power-cut evidence.

## Generation reservation after a selected overwrite

Pass `--refill-frontier-only` to run a separate 17-boot matrix. After
acknowledging two native overwrites, stop an attempted fold after the
reservation flush but before any successor receipt is durable. The entire
member must match the old image except for the new high-water record. Both
cold readers must return the acknowledged bytes without writing. A second
cold fold must advance beyond the new high-water mark, and retry must
select a covering root readable by both carriers. Damaging the first new
reservation must make native writable import refuse without changing the
member. On separate copies of the initial cut, FUSE must retain the intact
reservation and advance it before acknowledging a synchronized directory
creation. Header, body and footer damage must deny writable Pool import
without changing the member. Read-only FUSE returns the exact selected
file on header or footer damage and refuses body damage. These are VM I/O
faults and synthetic record tears, not physical power-cut evidence.

## Read-only EOF replay and writable refusal

The shared raw replay code bounds a witnessed scan provisionally, then
checks the selected rows, their exact homogeneous width, and the witnessed
geometry. The mounted reader presents only a contiguous, authenticated
append to a dense predecessor. A clean selected append is still not
writable. Covering-root replay and retirement are not enabled for EOF
entries; the existing overwrite recovery path remains enabled. A missing
witness is not authority to clip replay.

The same eight staged singleton members went through `tidefsctl` import
and named mount with native VFS (Linux 7.3.8) and the userspace FUSE owner
(Linux 7.0.0-44). Four mounts returned the old 4 KiB prefix, including
three with torn unselected framing; one new normal plus the witness
selected 8 KiB. Both mounted views reported the same nanosecond mtime and
ctime, block count and EOF. `SEEK_DATA` found the appended bytes, `SEEK_HOLE`
returned EOF, and write-open returned `EROFS`. Both refused two selected
corruptions and a witness inconsistent with the verified old width before
mounting. All eight writable imports also refused on both owners. Every
member matched its original SHA-256 after both modes.

The existing `--overwrite-faults-only` control passed in 62 boots against
the changed raw replay and native module before the FUSE-only seek fix,
including writable recovery of a previously selected overwrite. Rocq
checked the no-write admission rule independently of the cutoff and the
dense data range through the selected EOF. These were staged media and
injected I/O faults, not checks of an exact installed package or physical
power loss.

| Retained check list | SHA-256 |
| --- | --- |
| Native VFS | `04327d03dfeea059878419e4e3f0f3969fbc900a185d3df43322438ded2e29f7` |
| Userspace owner | `8becd5dd6f9463a7321956acd14ef1ec887f0509201b2b1d4524da01a9cc1089` |
| Existing overwrite control | `8659adf55082471cf0f4a0bf0f065a45c3b81a8845717d6b3deb22a235bef959` |

## EOF refusal before FUSE label activation

On Linux 7.0.0-44 the old mounted owner refused three cleanly selected
EOF prefixes (uncovered, exactly covered, and the different successor
below). Each refusal wrote 640 bytes at member offset zero twice: once
to activate the label and once during unwind. All three final hashes
matched their inputs, so hashes alone missed the writes.

With the check in the read-only access probe on the held members, both
`pool import --no-mount` and the named `probe-selected-root` QA entry
refused all three inputs. The traced member descriptors had no write,
truncate, allocation or flush calls; no filesystem mounted or live Pool
owner remained. Each full image was unchanged. Probe and writer use
one width rule; the probe uses the selected first-entry location rather
than an unselected update at the same key. Ordinary read-write import
and a named FUSE mount of the settled control still persisted a newly
written, synced file through export and cold read-only import. The stock
read-only path still returned the uncovered 8 KiB and refused the
covered case; the later private covering-root reader was not in this build.

Rocq checked `MountLabelActivation.v`: a writable EOF refusal leaves the
claim pending and unwind cannot write labels. Resolving a read-only mount
or seeing no selected EOF retains the existing access decision. This
was an offline userspace build on staged media, not an installed-package
or physical-cut check. Baseline trace check-list SHA-256
`749be155f6a8616adfa6143fd5498d3a54966091fa8337d450ee17da1200b070`;
corrected owner check-list SHA-256
`c7d1182dbd697246d15b409b80d6e0731a7b39099619295a985fa6f1d50a849d`.

## Read-only covering-root admission

Native VFS and FUSE now distinguish the selected append's authenticated
base from a successor that covers it. The base still needs projection.
A covered root must follow the base and match the inode incarnation,
data version, dense EOF, both timestamps, and installed append bytes.
The reader returns the installed view without reapplying the append.
A mismatch does not fall back to projection. No writable admission or
on-disk format changed.

The Linux 7.3.8 native module and Linux 7.0.0-44 FUSE owner each reopened
the same eight retained images. Pending and prepared states kept the
original selected view, including a different unselected prepared graph.
The exact cover, the one-normal cover, the interrupted clear, and the
settled fold returned the same 8 KiB, 16 blocks, and nanosecond mtime and
ctime. The selected successor with the wrong timestamp refused the named
mount on both carriers. Every member hash stayed unchanged. The one-normal
case is derived from existing choices, not a cut; the other cut images
are the VM fault outputs below. This used an offline userspace build and
the pinned native module with the retained native import/mount CLI, not an
installed release.

Rocq checked `OrdinaryAppendCoverRead.v`: the installed view requires
exact successor evidence; matching coverage with a mismatch never projects;
projection requires the exact base. Mounted check-list SHA-256
`69227f263b980632d6c5572f87f6bb8e9eeca52bca3cc7cfea10e58ad2bc8cf7`.

## Writable FUSE handoff of an installed EOF cover

Ordinary Linux FUSE on a retained plain raw singleton can hand a verified
cover back to the writable Pool before activating its labels. The headless
Pool import may do this for the selected child; an explicit mount must name
that filesystem. The probe holds the ordinary import lock and uses the same
open member as the subsequent writer. It rechecks the selected root, exact
prefix and current raw stop, then checks space before writing. The order is
selector clear, head tombstone, child tombstones, then writer-label activation.
Each phase is synced and read back. There is no producer or format change.

For an interrupted same-receipt clear, two old normals keep the bound; the
probe settles the old choice, then clears it. One new normal and its new
witness keep the unbound choice; the probe verifies the old bound only as
cover evidence and settles the unbound choice without selecting another
receipt. A later import with all copies already unbound does not replay the
old rows, even if a retirement write failed. This does not reclaim their
physical bytes or extend generic read-only or block-probe authority.

On Linux 7.0.0-44 the actual FUSE owner refused the pending prefix, a prepared
or one-normal receipt change, a wrong installed timestamp and an explicit
mount of the wrong dataset. The failure paths published no owner or mount,
issued no member write or sync, and left each member unchanged. The settled
cover and a retained witness-only clear both admitted the same receipt and
retired the five old records. On disposable copies, injecting `EIO` into each
of the three selector writes, the head retirement, and the child retirement
left writer labels untouched. After each failure, a cold read-only FUSE mount
returned the exact 8 KiB, block count and timestamps; a fresh writable owner
mounted it and a new synced file survived a cold read-only mount. Four more
injections during clear recovery passed the same checks. Native VFS on Linux
7.3.8 read the same five interrupted states exactly across fresh boots;
each native read left the whole image unchanged.

`OrdinaryAppendCoverRetire.v` checks the ordered transition and the two
supported retry choices. The guest b851 offline source build on `af9dc050b`
plus the handoff change used pinned Rust 1.88. FUSE first-failure check-list
SHA-256 `c0e4febe2e85f25f7f900b82ba70ac6d3ebf4a508a1e709f2b875c1c07358207`;
second-failure check-list
`38b481939d880a3fdfec4dde708c3578ba066515b36100be586ec013af8eac06`.
The native reader check-list is
`c16568c86fe91cef724de8811ebb56c46283ba2db39a46b3baef2928e139cf8d`.
These are write errors before the selected writes, not torn-write or physical
power-loss tests. Unrecognized selector splits with an active EOF prefix
still refuse writable FUSE. No sustained throughput or installed release is
qualified by these checks.

The exact `3db1ca2de` package rebuilt and matched the three TideFS outputs
in the same QA guest. The selected pinned kernel was Linux 7.3.8. The bundle
refused an unsigned manifest and a wrong revision pin, then imported all 42
store paths into an empty disconnected receiver with an ephemeral QA signer.
The installed FUSE CLI and adapter repeated all six no-write refusal cases,
five first-failure cases and four second-failure cases. The recovered file and
new synced successor reopened exactly. The five installed first-failure
images are byte-for-byte identical to the native read inputs above, and the
installed kernel and module hashes match those used for the native reads.
This does not constitute a separate operator rebuild or a physical cut.
Package check-list SHA-256
`178155a1d93896eeff98c742cd5007494c77e9965fac7964f3cbe1f4bc3e3803`;
installed carrier checks
`c4768a30fef2e11babdf509f06459f6c48137c329ee6c0bb760f2a557d15b101`.

### Deliberately torn selector copies

On scratch copies of the installed `3db1ca2de` fault outputs, the test
replaced the first 112 bytes of a 216-byte selector with the corresponding
bytes from the already persisted same-receipt clear. No new choice was
encoded. All four cold FUSE mounts preserved the exact bytes, layout, times
and whole-member hash. A torn witness with two old normals and a torn first
normal with an old mate and clear witness both refused writable import
without a member write or sync. With a clear first normal and torn lagging
normal, or a clear witness and both normals torn, the unbound import
admitted a new synced write and recovered it cold. These are synthetic copy
tears, not observed physical write granularity or power-loss evidence.
Installed check-list SHA-256
`016c888c06d11428f97cbc344b846875f8949c0fccafec1de1aebdedf07cb6a7`.

The FUSE retry recognizes those two still-bound outcomes only under the
same retained singleton claim and verified installed cover. It reads all
three selector copies successfully. Each byte of the damaged copy must come
from the exact selected bound or its exact same-receipt clear. Other bytes
and read errors do not authorize repair. It rechecks all bytes, restores only
the damaged role to the old bound, then syncs and reads back the three copies
before continuing through the existing clear. The old normal mate stays
intact; neither a torn copy nor a witness can select a different receipt.
This does not change ordinary selector election or teach the block owner to
recover a filesystem prefix.

The Linux 7.0.0-44 FUSE build from `a9eb5c982` plus this change recovered all
four original inputs, synced a new file, and read it cold. The two still-bound
rows retired exactly five records under the original receipt. Changing one
byte outside the matching encodings in each of those two rows preserved the
cold read but refused writable import before any member write or sync. Three
injected `EIO` cases—either restore write, or the witness write after restoring
the first normal—left labels untouched; each cold read and final writable
retry passed. The existing intact-copy failure matrix also passed. Four native
Linux 7.3.8 read-only boots on the same torn inputs returned the exact 8 KiB
and left each image unchanged. This used the retained native reader, not a
new native writer. Rocq checked `OrdinaryAppendCoverRetire.v` under the exact
copy, claim and sync assumptions. The focused build and Clippy passed.

FUSE recovery check-list SHA-256
`6c75dd3f712487359f030cf01b126cd8f01c325befe79d22c3bb66956792a43b`;
intact regression `f075fa860369936b6bfac49741bbcb1b0a99f67ee709829bd95aa7a53fe071a7`;
native reads `6da1f8b62c50619a19378aada9c8d9ce8df108bc24c02f316da6a656bd8f390f`.
The two repaired tears were constructed on disposable copies. They do not
qualify physical power loss, durability of arbitrary corruption, or an EOF
producer.

The exact offline QA package at
`1c8c66628fe6977ca342919f2e0101106d4d1cb0` repeated the intact and torn
matrices on a second empty disconnected Nix receiver. Both restored rows
returned the exact installed file, then a new fsynced file after cold reopen.
All three restore-stage faults repeated with the expected media and no label
write; both out-of-profile tears refused unchanged. The installed VFS module
and Linux image match the four native read-only boots above. The package
contains 42 paths and was rebuilt against pinned inputs on the same host;
unsigned and wrong-revision bundles were refused. This is a QA install, not
release signing, an independent rebuild, or a physical cut.

Signed QA manifest SHA-256
`2e8d73577b49e639cbab62b9554a17b8be1304dc5d77d403349c53a638e07ed1`;
package evidence `80d886878ad9d8bbbd2c1c4881be8416c27d716221c782d85d4ec5b023ff9777`;
installed evidence `7e8dc2cb0c954bc3d805217d74b2adfbac31bd82e3941aef3de390eeaef15695`.

## Private covering-fold and selector-clear trial

Starting from `5570a8873`, the trial folded two already selected 4 KiB
append entries on a disposable singleton. It used the real native growth
planner, receipt publication and mount path, with no producer and no wire
change. The native module and read-only userspace package built offline;
the native import CLI was the retained harness on Linux 7.3.8, and FUSE
ran on Linux 7.0.0-44. These were private overlays, not an installed
candidate or evidence of physical power loss.

The initial append prefix had selector generation 6 and Pool receipt
birth 76. The signed covering graph moved the receipt birth to 102 at
generation 7, keeping the append bound until a separate generation-8
clear. QEMU block write errors stopped the native mount at three points:

| Verified selector state | Normal generations | Witness | Cold view |
| --- | --- | --- | --- |
| Cover staged, first normal write failed | 6, 6 | 7 | Old root plus both selected entries |
| Cover selected, clear-witness write failed | 7, 7 | 7 | Installed cover, original bound still selected |
| Clear witness persisted, normal write failed | 7, 7 | 8 | Installed cover, original bound still selected |

Both read-only carriers returned exactly 8 KiB, 16 blocks and the selected
nanosecond mtime and ctime, with exact EOF, seek results and `EROFS` on
write-open. Each read-only check left the entire member unchanged. The
separate one-normal case reused a real old normal on a copy of the
selected-cover image: the live write fault aimed at the second normal
failed a write covering both sectors, so it did not establish that state.
Both readers passed the synthetic one-normal case. Native writable retry
from the staged, covering, clearing and synthetic split copies settled
three generation-8 choices at receipt 102 without selecting another graph.

Rocq checked that the abstract installed read requires the exact coverage,
inode incarnation, generation, EOF, timestamp and appended bytes and
that mismatch cannot fall back to projecting the old tail. The model
assumes authenticated inputs. The trial does not qualify writable FUSE
recovery. It gives no performance result and enables no production writer.

The retained QA check-set manifest SHA-256 is
`1788498ed96398738e7af97321119d0d17ecf9c1ec6fcf32b9b8e2a8a497328f`.
The individual native interruption and FUSE cold-read check lists are
`14a9c42d43a1b2080618b335f0ed830755a84033995cbbdf2170e0ecc62d93d0`
and `c5696c361ed15a9ce197cdde83597a7884145b48df02b0ab4739255c15bdde8f`.

### Refusal before changes on retry

In a one-row control, a fixture reduced only the native append-window
limit to 12,563 bytes for a complete 12,564-byte fold quote, including
retirement. The real credit check returned `ENOSPC` before a writable
mount or any change to the member. The exact 4 KiB prefix and timestamps
were still readable. This checks the byte boundary, not a naturally full
member, record exhaustion, or placement rollover.

A separate fixture requested a different timestamp when staging the
covering graph. The existing growth and publication path wrote the
successor at the same receipt birth and with the same intent bound as
the exact control. An injected write failure left both old normals and
the different prepared witness. Retry with the unmodified trial module
refused with `EUCLEAN` and changed nothing; native and FUSE read-only
mounts both recovered the exact original append and timestamps. In a
separate arm with all three copies selecting the different graph, the
instrumented mount itself refused on re-admission, before clear. Cold
native and named FUSE mounts refused the selected mismatch without
changing the member or falling back to the old projection. The FUSE
check targets `tidefs/fixture`, not the unnamed Pool-root mount.

Rocq checked the abstract no-effect transition for short byte or choice
credit and a different prepared graph, and the funded exact control.
The model assumes exact graph comparison; the mounted checks exercised
the byte and timestamp cases, not every credit dimension. The private
native and FUSE refusal check-list hashes are respectively
`9e4efbb0818d70478a6e43968bb9d7f786fc5aaf4b5d93c3d795dd60ae6faadc`
and `a7df5fcda6f083b8908df56725662b9f9cb17d6d17e04e1f59a043947e9a9db8`.

### First native reuse after a one-row fold

The uninstrumented trial module folded a single 4 KiB append, then
acknowledged a one-byte `O_DSYNC` overwrite and `fdatasync` on that file.
The raw log showed a head tombstone followed by two child tombstones and
new data, entry and head frames at increasing sequences. The three new
frames reused exactly the old keys; the covering Pool receipt did not
change. Cold native read-only mount returned the exact changed 4 KiB
without changing the member.

A block write failure after the head's flush stopped child retirement.
The in-flight overwrite, read through an existing descriptor and
`fdatasync` all returned `EIO`. The entire raw tail beyond the covering
root held just the head tombstone and a clean stop. A cold read-only
mount returned the exact pre-overwrite file without writing. A fresh
writer reused all three keys by installing a new bound after the head
tombstone; the old child frames were not selected, and the next cold
mount returned the exact new bytes. This tests one interrupted retirement
phase on the 4 KiB, single-extent lane, not multi-row slot reuse or a
physical power cut. Trial check-list SHA-256:
`50f0d3237199593db13caa4be841f95fa7ba9d43acceaa1aa5dda30c30e51f75`.

### Native overwrite after FUSE retirement

The exact `1c8c66628` package mounted the same 8 KiB file with native
`--range-writes` in three fresh KVM boots. FUSE had either cleared the bound
but written no tombstone, retired only the head, or retired all five keys.
Every one-byte `O_DSYNC` overwrite at offset 31 failed with `EOPNOTSUPP`.
The already-open descriptor still returned the exact old data; `fdatasync`
succeeded with no new write to drain. After unmount/export, each member was
byte-identical to its input, and native and FUSE read it cold without a
change. This does not qualify reuse or make interrupted retirement a
prerequisite for the failure: the fully retired control refused too.

The native range check accepts a write within one allocated extent, but
`quote_overwrite` still passes the 4 KiB write limit to
`single_checkpoint_extent` to construct and fund the future fold. The
selected cover has one 8 KiB chunk and one 8 KiB allocator extent. The two
append intent rows do not imply two extents in the covered root. Removing
the quote would acknowledge data the native owner cannot fully sync or fold
at capacity. Installed refusal check-list
SHA-256: `cb4e5b6a8e2e02c11dbc41a861f3f1d5047fd183a06cf257cc7743b4fb42983e`.

### Native one-chunk overwrite fold

The candidate module built on `aa8f2b943` plus this change was loaded on
Linux 7.3.8. The kernel and CLI came from a fresh offline install of
`1c8c66628`; this was not yet an install of the integrated revision.
Each handback started on a separate copy of the exact 8 KiB member above.

| Row | Observed result | Check-list SHA-256 |
| --- | --- | --- |
| All three FUSE retirement states | One-byte `O_DSYNC` and `fdatasync` returned success. The existing fd and both cold readers saw the 8 KiB with only byte 31 changed; the cold members did not change. The same Pool receipt selected exactly one new 101-byte overwrite entry, no second-row versions. No-deletion needed five tombstones; head-only and fully retired needed none. | `7f332d3804c21302e1128d990bf9afc47eb9e9dff255f9983c8efd1c43ed2489` |
| First normal of the new range fails | `EIO` and live fencing. Both cold readers saw the old bytes. Retry retired only the three new orphan keys, preserving their unselected physical records, and selected a fresh one-row prefix. Both cold reads then saw only the one-byte overwrite. | `ac72b15496fcacab96b10b32dd77888c77ad657e65c7255087587bdb5c75a67c` |
| First normal of full `fsync` fails | `EIO` and live fencing with an exact prepared fold. Both cold readers still returned the acknowledged overwrite. Writable retry produced the same member bytes as uninterrupted `fsync`, including a settled unbound selector. Both cold reads left it unchanged. | `6d099ae481b3718542bf50d2f766924aedb3c84c227aa3ad0018c05ac79b78da` |
| One 128 KiB extent and nonfinal hard-link removal | Native drained a full 32-row window, refused 4,097 bytes, accepted 4,096 bytes and finished full sync. Removing one of two links also folded a pending 8 KiB-file overwrite and preserved the already-open fd. Both cold readers checked bytes, EOF and block counts. | `62641f23e8df552206f3ad47522c3f863042c1a60f25913fbbf56e5f8568daf6` |
| Instrumented admission limit | A separate test module narrowed only the cursor's tail bound. One byte short of the combined old-retirement and new-publication quote returned `ENOSPC` and left the whole member unchanged. The exact byte budget on a second clone performed five deletions and selected one entry. Both cold readers agreed. | `8690e1be8a6328fa3433b37f90194ff678975812f0e6e88a10a60d55acd7387b` |

Uninstrumented module SHA-256:
`f08eba97858b77cd08900259b5fb2e474babe4f5ab2bfaa07c3d5e3e3fe44411`.
Rocq 9.3 compiled and checked both the intent-credit and new fold models
(47 closed results, five new). Proof-log SHA-256:
`5a9fb25ce296b008266b837dedfba73408092e6a9b65968660ed0d34b3ce0461`.
These are Linux/KVM and injected I/O failures. They do not measure natural
near-full media, physical power loss or OpenZFS parity.

The exact `96fdbadbc9493c7cdbae2d1bed6ea7b0a03e088b` QA package installed
into an empty disconnected Nix store (42 paths). A second disconnected
install supplied the CLI, kernel and VFS module for twelve KVM boots.
All three handbacks passed the mounted write, stale-key retirement and
both cold-reader checks. Full `fsync` and the injected failure at the
first normal selector reproduced the prepared fold and a byte-identical
retry. The source-stage and offline rebuild agreed on the workspace and
both module outputs; this was a same-guest rebuild with a preloaded pinned
kernel, not an independent release rebuild.

| Exact QA artifact | SHA-256 |
| --- | --- |
| Archive of the integrated commit | `61551e64ded7738eed7e2d6c80b3a5ed48694088cc3228e662dada4a35236481` |
| QA bundle manifest | `9a0f5bb61f85b02a333e16f2b84be0fea0266f8426e1452f61f8dce591a93663` |
| Package check-list | `bbe3f121e95f4ffdec2c7f3d59da9748d5910f7aeb4731e9b2e72c9dd516353e` |
| Installed handbacks and full-sync recovery check-list | `acf73538d5f08109aa937ec66d2c2fd26f598fc94b335a0f1bd5a8c500fff2f9` |

### Matched OpenZFS file comparison

TideFS `96fdbadbc`, the earlier `1c8c66628` native control, and OpenZFS
2.4.5 ran on the same rebuilt Linux 7.3.8 kernel with the reference's
pinned deflate support. This kernel is for comparison, not the stock QA
package. Each run used a fresh 128 MiB disposable virtio member with the
same cache policy. The workload used 4 KiB `pwrite` with `O_DSYNC`,
`fdatasync` after each write, and full `fsync` after each group. Throughput
includes all three calls; group p95 includes full sync. The reference
used an ordinary file with `sync=standard`, 128 KiB recordsize, and
compression off, not a zvol. All 27 complete runs returned exact bytes and
EOF after a post-acknowledgement KVM process kill and a fresh boot. Native
verification used a read-only mount and left the member unchanged; OpenZFS
reopened writable to permit log replay before the cold check.

Medians of three runs per arm. Group p95 is reported in milliseconds.

| File | Writes/run | Writes/full sync | Native MiB/s | OpenZFS MiB/s | Native p95 group | OpenZFS p95 group |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 KiB | 120 | 40 | 1.445 | 3.002 | 112.942 | 56.975 |
| 8 KiB | 96 | 1 | 0.297 | 3.074 | 16.158 | 1.305 |
| 8 KiB | 360 | 40 | 1.338 | 2.762 | 135.531 | 62.695 |
| 128 KiB | 360 | 40 | 1.083 | 2.981 | 164.024 | 57.461 |

All completed shapes miss the OpenZFS gate. The spread for several metrics
exceeds 5%, but even the fastest native run is slower than the slowest
reference run in each row. The former 4 KiB build reached 1.449 MiB/s and
111.435 ms p95 group; those results do not distinguish the two native
builds. At 8 KiB, TideFS's median per-run p95 for the explicit `fsync`
alone was 9.953 ms when called every write and 15.644 ms when called after
40 writes; neither number identifies the underlying cost on its own.

The 128 KiB native run with a full sync per operation stopped on write
58 after acknowledging and fully syncing writes 1–57. A repeat checked
the entire file live after the refusal and cold after killing the VM.
The three receipt copies were identical and unbound. The raw append stop
was 8,658,498, leaving just 25,021 bytes below the initial span's fixed
cap at 8,683,519, but 125,559,230 bytes to the end of the actual member.
The log had 58 complete chunk frames: one seed and one per full sync.
The next full fold alone needs a 131,116-byte chunk body. This is a
funding refusal at the initial span, not a full backing member. A
separate capacity run with a full sync every 40 writes completed all
384 writes with an exact final bound prefix after the VM kill. The
separate paired 360-write 128 KiB row completed in all six runs and
missed the gate: 0.363× reference throughput and 2.854× group p95.

| Evidence check-list | SHA-256 |
| --- | --- |
| Matched kernel and executables | `342b454190406c564d64e82cf4ed583488426dd39253e47dda2e62324e40b0db` |
| First timing run, including incomplete 128 KiB row | `da6e72b6cfd5507bb304cfcf3a81190b2b11f1d5bf939d99d4404bb25f7dc779` |
| Exact capacity prefix and cold controls | `4119a56d8ff6c4cbc8f88cb678e725698d28a6393deedae3b4958ae43bafadbb` |
| Separate paired 128 KiB batched row | `97aa89a78fe06824c45b9e3d2ccaa6032959c87411ee3bc52c9ec262976f2229` |

### Attribute native full-sync latency before changing it

On stock Linux 7.3.8, three measurement pairs each took the same first 40
writes to a 128 KiB file on identical 128 MiB member clones. The workload
used a 4 KiB `O_DSYNC` overwrite, `fdatasync`, then full `fsync` on every
iteration. All six writers survived a QEMU kill after the final
acknowledgment and read back byte-exact on a fresh native read-only boot;
the readback did not change the member. No trial moved the span. The
private timer build used `3f5d9dad5` (same native sources as installed
`96fdbadbc`) with timestamps and logging only. The installed control and
instrumented medians for elapsed time were 975.48 and 966.47 ms; medians
of group p95 were 26.85 and 26.50 ms. These are native attribution runs,
not additional OpenZFS comparisons.

| Timed work | Median sum over 40 writes | Median share of total |
| --- | ---: | ---: |
| Range quote, including root admission | 176.77 ms | 18.3% |
| Fold admission and successor re-admission, excluding intent clear | 237.63 ms | 24.5% |
| Fold graph planning | 69.47 ms | 7.2% |
| Fold publication, including its barriers | 256.77 ms | 26.2% |
| Covered intent clear, including its barriers | 76.17 ms | 7.9% |
| All timed member barriers (overlaps publication and clear above) | 342.03 ms | 35.4% |

The 40 full syncs made 120 publication barriers and 80 intent-clear
barriers in every instrumented arm. Across the range writes and full
syncs there were 358 completed barriers per arm after excluding mount
admission. Merely moving or caching the range quote cannot address the
majority of the cost even if its entire measurement disappears. Do not
elide a readback or a barrier to reach a timing target. Separate repeated
admission work from durable selection and measure the same contract.

Private module SHA-256
`22a3809bcd7ab681917040d6dd55de464736607a7c1c7f2588f240de19d4e1ae`;
verified evidence SHA-256
`d46bb4f921d1607b72658a074e5f0e4c06647b9ac0add69ced69fe67029c1f90`.
The runner's last print named the old manifest and exited nonzero after
all 12 boots and creation and verification of the correct manifest.
The retained consoles and images were checked again independently of that
print, and the measurements were recomputed from all six consoles.

### Private span replenishment trial

Do not enable this candidate. On the stock 7.3.8 kernel with the installed
`96fdbadbc` CLI and a candidate native module, replenishing before the next
range completed all 96 and 320 fully synced writes on separate 128 MiB
members. The 320-write native-only run moved from span generation 1 to 4.
A separate member initialized with the ordinary FUSE root allowed both
native and FUSE to verify all 320 writes, EOF, mode, owner, link count and
exact nanosecond mtime/ctime without changing the member.

Two targeted virtual I/O failures exercised the first span move, not a
physical power cut. At sector 536, neither span selector moved. At sector
544, only the first moved. In both cases the live writer returned `EIO`
and fenced, the three Pool receipt copies stayed identical to their
predecessor bytes, and both cold mounts returned the last 57 writes and
identical metadata. Writable native retry succeeded in the first case;
it refused the valid split with `EOPNOTSUPP` and no member changes in the
second. Before the native failure could be treated as a lost write, the
comparison verified the successful uncut write 58 against the same seed.
Do not replace the refusal with choosing the older span, and do not call
read-only survival writable recovery. The existing native split-span
admission and its interaction with the shared checkpoint work need a
separate recovery result before integrating this change.

On a separate exact clone of that split, the installed FUSE owner
settled the mate to the surviving newer span, acknowledged the next write
and full `fsync`, and exported. Both cold readers then returned exact
bytes and metadata. A native writable handback accepted another write
and full `fsync`; both readers agreed after that export too. The same
sequence passed on a settled control. This is evidence for the existing
userspace recovery path, not native repair or an acceptance fallback.

| Private evidence check-list | SHA-256 |
| --- | --- |
| Native 96- and 320-write completion | `33b5339f1ef695981bb2e08ea42c62c9a28482334b19a5dd3d2a9bc0393a6bd4` |
| Native and FUSE before and after the two selector faults | `00a25567be38ce8b5cdd7898484e62052f2ac1dec734c02e3b93636dab947e46` |
| FUSE repair and subsequent native handback | `c3a0648e09ee04365e801edcc6f8b563b75f49b94b4c6dc1b37094cb07ab4131` |

### Repair the split inventory with native VFS

The installed `96fdbadbc` control refused writable import on the real
split described above. The recovery candidate held that same member
without writing at Pool claim. A wrong-key mount returned `EKEYREJECTED`
with zero device writes. An authenticated named mount repaired only the
older selector (the 88-byte image was the only member difference),
without moving any of the three Pool receipts or issuing a range.
After a QEMU kill, both cold readers returned the exact 57 acknowledged
writes, EOF and metadata. The next native overwrite and full `fsync`
also recovered exactly through both readers.

An injected error writing the repair at sector 544 returned `EIO` and
fenced the live Pool; the immediate remount failed with `EUCLEAN`.
The member remained byte-for-byte identical to the interrupted seed.
Both readers recovered the original file, a fresh native owner repaired
it, and an independent follow-up write and full `fsync` passed both cold
readers again. An erased mate and a damaged selected inventory refused
writable claim without changing the member; the erased-mate case still
read exactly through both cold readers. An ordinary settled member
remained readable. These are 26 virtual boots on stock Linux 7.3.8 with
the installed `96fdbadbc` CLI and a candidate kernel VFS module, not an
exact whole-package install of this change or a physical power cut.
The native block module built, but this repair mode is not granted to it.

| Evidence | SHA-256 |
| --- | --- |
| Rocq 9.3 log (13 closed results across both models) | `6e9db3f5ed9bbd639715fb8284950043bbf2aae70e099539594e8b951729ff81` |
| Linux 7.3.8 native VFS module | `a267464a387a98780b7ec529dffc731923898411a536c1e730b3fe003b15c433` |
| Linux 7.3.8 native block module | `7c214c5f10e9806ca6291d5c11030d25f360ac69ea72c16a73d4c4ff067439ef` |
| Mounted repair, refusal and cut check-list | `a3000b71a70ddecd56649263e396085bddf9e23afec7038dc3098eb3f4727be4` |

The exact `5ca602b8b36292a8ae83d5428d706fb35182b282` package subsequently
installed all 42 paths into an empty, disconnected QA store and repeated
all 26 mounted cases from a second empty receiver. The installed native
VFS and block modules matched the candidate modules above byte for byte.
The installed CLI and kernel, rather than the earlier `96fdbadbc` CLI,
served the repeat. Source tree, declared outputs and the separately
resolved derivation paths matched; the same guest rebuilt the workspace
and both modules and Nix compared those outputs. The prebuilt pinned
kernel was verified, not separately rebuilt in this run. Unsigned and
wrong-revision transfers were refused before import. This used a local
QA key and one guest, not the release signer or an independent second
operator. It remains virtual-cut evidence.

| Installed evidence | SHA-256 |
| --- | --- |
| QA bundle manifest | `c5ba408176ad4442f5ade1c9e5e71c5d26e6d11762d51acb9d46ea0517335690` |
| Exact package and offline install check-list | `6670078563ddc2310526a6a10d6bfb9a17453b4a6adaa4c8fb2c510763409208` |
| Installed mounted repair and refusal check-list | `88e12017d003f029aaf6a07fc6415125324eeb025d831b26ad43312f4a795c82` |

## Replenish a mounted empty range

The native writer first checks that the overwrite is supported and quotes
its real one-extent fold. When the current range is empty and unbound but
has insufficient credit, it quotes a successor for the new range, the
previous unbound cleanup, cold fold and stop, and the next cleanup. The
quote includes the difference between the planner's data-area reserve and
the append reserve, which also counts the trailing label. Transition and
retirement use the existing inventory path. The writer does not swap
cursors until strict re-admission confirms the settled span, the unchanged
named root and file generation, and the same cleanup head. An I/O error
reading that head is not zero pending cleanup. An error after a write
attempt fences the current owner. No change to format or scan bounds.

Against stock Linux 7.3.8, 41 QEMU boots covered the installed `5ca602b8b`
baseline, candidate, and both cold readers. A 128 MiB member seeded by
FUSE stopped at write 58 with the baseline and its bytes did not change.
The candidate completed 320 4 KiB overwrites with full sync on a 128 KiB
file and reached at least span generation four. After a hard VM stop,
native and FUSE matched byte for byte and agreed on mode, link count, UID,
GID and nanosecond mtime and ctime. With I/O errors at each of the two
selector writes, both recovered the same last acknowledged write (57).
A second I/O error during native mount repair left the split image
unchanged and fenced that owner. A fresh owner repaired it and write 58
completed. On 1792, 2048 and 2304 KiB members, the candidate returned
repeatable ENOSPC after 7, 9 and 10 full-sync writes; both cold readers
found those exact acknowledged contents and metadata. No artificial space
quota or cap was used in those three rows.

Rocq 9.3 reported 54 closed assumptions checks across the intent and
fold models, including six replenishment admission/recovery properties
and the planner/append reserve inequality. Both native modules compiled
against the pinned stock kernel. Rustfmt 1.88 reports differences on the
three touched files even in the base revision; there is no clean
workspace-format result. This run used private modules with the exact
installed baseline CLI and kernel. It is not an exact install of this
change, a physical cut, or a matched OpenZFS performance result.

| Evidence | SHA-256 |
| --- | --- |
| Mounted checks | `ff1a9bc3c020871107e7bffea3b5d46a17a565db7f72c29e159042bf83802c7e` |
| Source check-list | `1f91c60d64966afe37fd00f024d99d66a60bace0d2fa1d2edecea3a17401f966` |
| Rocq log | `31342c7e8c899fc593023290c00283816997bdf365c91f88894f2e28c55be716` |
| Native VFS module | `3fdf304ac0de88b0c0b64c5bc3e9181b787605465629aedc6e8e516baec652b3` |
| Native block module (build only) | `4029a9e00d8097047959c6649e0a1ecefe3640abea1be47c2d4efe25a5eb181c` |

The exact `837133f1f9399619a0ba1ac12d70bfb579d8d2a4` package installed
42 paths into an empty disconnected QA store. Nix compared separately
built workspace and native module outputs in the same guest; the pinned
kernel was verified, not separately rebuilt. A second empty QA receiver
imported the bundle and repeated all 41 mounted cases with the installed
CLI, kernel and native VFS module. Both installed modules matched the
private build byte for byte. The previous installed module remained the
only negative-control module. This did not use an independent operator,
a release signer, or physical power-cut equipment.

| Exact installed evidence | SHA-256 |
| --- | --- |
| QA bundle manifest | `1a9c505c4630bb26849338adf8d4d4ef23d840d126abc35072fb8eee303998a1` |
| Exact package and offline install check-list | `6c2ed31fded2f2faedfb5e84fdc60400a888e21f1cfb6ec12442fc5491e7e602` |
| Installed mounted check-list | `075f83ec2eedecb522fa57e49a30f13f5324508cc6820d904243350a7ec93394` |

### Matched full-sync comparison after replenishment

The previous 128 KiB-file row did not produce a timing result because
write 58 returned ENOSPC. The repeat used the same pinned OpenZFS 2.4.5
reference, shared Linux 7.3.8 comparison kernel, 128 MiB member, two vCPUs
and 768 MiB RAM. Its TideFS CLI came from the exact offline build; its
native module was built from the same commit against the comparison
kernel rather than taken from the stock install. Both native arms seeded
the canonical root and the named filesystem before the timed interval.
Each round issued 96 noncompressible 4 KiB `O_DSYNC` overwrites,
`fdatasync()` and full `fsync()` after each write. Three native/OpenZFS
pairs ran sequentially, reversing order in the middle pair. All six
completed and a cold reopen after each hard VM stop verified exact bytes.

| Carrier | Median MiB/s | Median run p95 write + fdatasync (ms) | Median run p95 full fsync (ms) | Median run p95 whole cycle (ms) |
| --- | ---: | ---: | ---: | ---: |
| Native TideFS, `837133f1f` | 0.149 | 10.697 | 19.887 | 29.724 |
| OpenZFS 2.4.5 | 3.006 | 1.354 | 0.001240 | 1.355 |

TideFS sustained 4.95% of the reference rate, with 21.93 times the
cycle p95. Each individual pair missed both limits, even though the
reference varied between runs. This is a capacity fix, not performance
qualification. The earlier failed row is retained; there is no pre-fix
throughput number for the complete row. Cold metadata and recovery for
the exact stock install are measured separately above.

Matched evidence check-list SHA-256:
`3f17fb8ffecfe5d7189388f3f196eb4021cf4b799deab202046f1693075950c3`.
Comparison inputs check-list SHA-256:
`e4c6616a613f2bcc4b6b4632e5f465e83a299e0427b69fb7deb570836ef4dcda`.

### Cold file timestamps and isolated ENOSPC

These 17 boots used the same `837133f1f` installed CLI, stock kernel
and native module. Two clones of one settled 128 MiB member each
received three in-range 4 KiB `O_DSYNC` writes and `fdatasync()` calls.
One clone then completed `fsync()`. The VM stopped with the writer fd
still open, before unmount, close or export. Both read-only carriers
verified all bytes, EOF, mode, owner and link count; each cold reopen
left the entire member unchanged.

| State at the stop | Receipt choice (generation / sequence) | Intent bound | Cold native and FUSE `mtime` and `ctime` |
| --- | --- | --- | --- |
| Settled base | 4 / 61 | No | `1797678264.946097179` |
| `fdatasync()` only | 7 / 61 | Yes | Base time, not live `1797679182.380009331` |
| After full `fsync()` | 9 / 87 | No | Live time, `1797679192.245756407` |

All three receipt copies agreed in each case. The span selectors did
not change. The pending selected prefix already preserves data but its
current cold projection does not preserve write timestamps. Skipping
the full-sync fold without changing the recovered view would weaken the
observed file metadata guarantee. A replacement must demonstrate exact
metadata on both cold carriers, as well as writable replay, retained
views and bounded draining. This is a prerequisite for the existing
mounted overwrite durability design, not another implementation of it.

Separately, each already-full 1792, 2048 and 2304 KiB member accepted
neither of two new writes, but `fsync()` of the previous data succeeded.
A byte-for-byte comparison across the whole VM boot and forced stop
found no change on any member. Both cold readers then saw the same
bytes, EOF and timestamps for the last 7, 9 and 10 acknowledged writes,
respectively. This checks that the refusal is inert on those fixtures;
it does not cover every full or held-bound geometry.

Control evidence check-list SHA-256:
`d6768e4ccb9e06092ca3a095226843a74529374f96c9cf154f3564318458b889`.
Control inputs check-list SHA-256:
`7a5ecf70ec58762a7346c965803173984bb2cb0ae5d3b958e1a501f464470986`.

## Same-member read-only prefix

Run `run.py` with the installed CLI, kernel and VFS module, two fresh
working directories, and `--read-only-prefix-only`. This focused row
uses a disposable 96 MiB member and the existing native `cut` marker.
The host kills QEMU only after 32 `O_DSYNC` writes and `fdatasync`
complete. It checks all three unchanged Pool selectors and each entry
and head through the selected head of 32. Two cold native VFS and two
cold FUSE read-only mounts must return the acknowledged bytes before any
fold. Each mount must leave the entire member unchanged. FUSE also
checks the mount flags, refuses creation, and requires buffered and
aligned `O_DIRECT` reads to agree. On a separate copy, the test damages
only the last selected payload and requires FUSE to refuse activation
on the checksum error without changing the member. Clean FUSE and
writable FUSE followed by both read-only carriers serve
as controls. The row fails after collecting the controls if FUSE exposes
the older committed bytes. This is a VM kill, not a physical power cut.

`--read-only-prefix-refusal-only` checks the narrower safety boundary:
both FUSE opens of the pending filesystem must refuse activation with
the intent-recovery diagnostic, with no child mount published. The
clean and post-fold controls must still mount and serve the correct
bytes. Refusal does not pass the read-only prefix recovery row.

**Signed refusal repeat.** The [disconnected receiver](../offline-transfer/README.md#offline-verified-1e71b0b4)
from `tidefs/tidefs@1e71b0b4` passed the refusal-only row on December 14,
2026 UTC. The cut left all three Pool selectors unchanged and 32
acknowledged writes pending. Native read-only returned the acknowledged
bytes on both boots; FUSE refused both read-only activation attempts.
Neither path changed the member. The clean FUSE control returned the
predecessor, and after the writable fold both read-only carriers returned
the acknowledged bytes. This tests the earlier refusal guard, not the
read-only replay or the later retirement case.

| Artifact | SHA-256 |
| --- | --- |
| Same-member cut, selectors, and view result | `07d9259b61ce089e80ccb5a45ef01e3312212472b661c1f19e6645b92d115b76` |
| Combined run | `01ed9ce376c9bdb2311de268cc2438fa4623525a3ecf7964268745e334fef5a5` |

To check the later cut, run the same command with `--read-only-covered-only`.
The fixture stops writable recovery at the exact head-retirement write,
verifies the successor is selected on all three Pool selectors, and restores
only the exported labels if needed. Two cold opens on each carrier must
return the acknowledged bytes with the same full-member hash. FUSE
refusal is not a pass. On a separate arm, the runner installs the last
payload and entry from a second native cut on the same starting image.
Their framing and digests are valid, but the acknowledged final byte
conflicts with the selected successor. FUSE must refuse without writing
the member. This models a VM cut, not physical power loss.

### Both read-only overwrite cuts on the signed combined build

On December 14, 2026 UTC, the [offline receiver](../offline-transfer/README.md#offline-verified-0fbbd8279)
at `tidefs/tidefs@0fbbd8279a31294c41c88012c610487ecd07dd03` passed
both strict rows on the packaged Linux `7.3.8` kernel. At each cut, two
native VFS and two FUSE read-only mounts returned the acknowledged bytes
without changing the member. Before the fold, all three Pool selectors
still named the predecessor; buffered and aligned direct reads agreed.
After fold selection, all three selectors named the successor but the
head of 32 was still in place. The writable fold and clean controls
returned their expected bytes.

FUSE refused a damaged last payload before fold and a valid but different
tail after fold selection, without changing either test member. The checked
[projection model](../../proofs/mount-admission/ReadOnlyOverwriteProjection.v)
covers exact byte observation and non-mutation with authenticated inputs.
The VM tests check the actual mount and media for these histories, not
physical power loss, other write shapes, or timestamps.

| Artifact | SHA-256 |
| --- | --- |
| Uncovered cut and read-only views | `75f5ad76127744213fc216d376f60440e60e65e7a5cc97c219c59d835fedfe57` |
| Fold selection before head retirement | `67c136dd0586e1a6da2c72191b985152dfe0954a1e3a9a944c012fad6dd5017a` |
| Covered views and valid-tail disagreement | `9a3dc8a84fb85aec753f1e3aa918ca2fe9a0c2628a3e280304f0199b6c7e0144` |
| Damaged payload refusal console | `b76e5681dde70dbbc9791949299bf75ce0450cba2b397d855a311be4455242d5` |
| Valid-tail disagreement console | `d87aaea79559a448dc888281265186df08a1aed57c7be4457d39f3211dde7d67` |
| Checked projection model log | `614411534900e7d587af09187d4287b5db51135e41a104680709d5aad980593f` |

Run `--full-sync-only` to require an ordinary native `O_SYNC` overwrite
of a small, existing extent to survive a VM cut with exact bytes and
nanosecond mtime/ctime through both native VFS and FUSE. The failing
selector arm requires a write error, unchanged file offset, and an
owner fence before writable recovery. A separate two-inode arm checks
that refusal adds no intent and that the other inode's acknowledged
writes remain usable and recoverable.

Run `--reuse-empty-only` to cut a FUSE owner after mounted write, unlink
and sync pressure selects a reused empty raw window on a 64 MiB member.
First require a read-only FUSE mount of the unmodified cut. For native
admission restore only the original clean-export labels and verify the
entire byte range between those labels is unchanged. Check the guard file,
removed name and old file bytes through native VFS. On separate copies
replace the first header with an older-epoch record or arbitrary stale
bytes. Require unchanged read-only opens and an acknowledged native
overwrite in the same inventory window and under the same Pool receipt.
Check the selected head and trailer, then reopen the overwrite and guard
through both read-only carriers. Require native full sync to select a new
Pool receipt and clear the intent, and both carriers to reopen the same
bytes again without changing the member. Label restoration is fixture setup, not an
unclean native ownership transition or a physical power-loss result.

Run `--sync-growth-only` to require `O_SYNC` at exact EOF to survive a VM
cut without a separate file sync. It checks the first write to an empty
file and an accepted 128 KiB prefix of a longer `writev` spanning two
extents. Native VFS and FUSE must agree on length, bytes and nanosecond
mtime/ctime. With a normal selector write failed, the writer must return
`EIO` without advancing its offset, fence the mount, and leave the old
read-only view available until writable repair selects the exact successor.

### Installed native xfstests `generic/001` on `aaf6e1b43`

The QA guest installed the signed `aaf6e1b43` package into an empty
private store. It used the exact packaged CLI, Linux 7.3.8 and native VFS
module to run `generic/001` from xfstests
`63a29724a85f1999e49bf0a9bf0d22643b6116e5`. The test and expected output
matched the pinned Git blobs. The existing diagnostic harness adapts
xfstests to TideFS's `none` mount source; it does not supply a TideFS
fsck. Each arm started with a fresh 2 GiB whole virtio member.

The test reported a pass in all three pairs, but the outer wrapper
incorrectly required the test mount to remain present before attempting
its own unmount. It therefore exited 1 in both arms. The corrected
one-pair run checked mountinfo after the row: xfstests had already
unmounted both filesystems. In both arms the row and guest then exited 0.
All five copy-and-check iterations and cleanup matched the expected
output. The console retains the common runner's `umount: bad usage`
message from the row log; it did not leave either test mount present.

The corrected pair took **90.36 s on TideFS and 3.46 s on ext4**. The
first three pairs had diagnostic medians of 90.69 s and 3.46 s. This is
one native correctness row and a large performance miss, not a stable
performance qualification or a test of cold recovery after the row.

| Guest artifact | SHA-256 |
| --- | --- |
| Initial pair, wrapper failure | `534561bc771b62e3b70a44c6abda61cffe3ac5150a55e427df460439e323b7a2` |
| Three pairs, wrapper failure | `737ad08222b27604608517a6cae841bfc54d855be49f256039ae5bfa809fc845` |
| Corrected pair, with mountinfo check | `ae30c82677860bbe76e1cb9fa3105a5e2392551801d6f13fa1f10aae067313db` |

#### Attribute the full native row

A separate pair on the same installed package traced syscall residence
while running the identical row to completion. Both arms passed the
row and the final mountinfo check. The traced wall times were 109.43 s
for TideFS and 19.70 s for ext4. Do not compare this ratio with the
untraced run: tracing changes the cost of the workload.

| Traced calls | TideFS count / summed seconds | ext4 count / summed seconds |
| --- | ---: | ---: |
| Write family | 2,935 / 44.005 | 1,419 / 0.063 |
| Open family | 22,941 / 21.581 | 23,075 / 0.889 |
| Remove family | 975 / 20.525 | 985 / 0.069 |
| Rename, link and mkdir | 337 / 4.138 | 341 / 0.033 |
| Copy, sendfile and splice | 1,013 / 0.040 | 2,004 / 0.257 |

These are syscall residence sums, not exclusive stages or a breakdown
of wall time. The write group includes output outside the tested mount;
copy may fall back to reads and writes. This trace did not label file
paths, publication types or lower requests per syscall. The paired
guest `/sys/block/vda/stat` deltas, measured across the row, were 22,303
completed writes and 8,929 completed flush requests for TideFS, and
204 and 39 for ext4. The flush-time counters advanced 693 ms and 4 ms;
those are guest-device accounting, not host or physical-media latency.
The run neither attributes the gap to the device alone nor establishes
equivalent acknowledged durability under ext4. It does show why
optimizing isolated rename or `copy_file_range` alone is not a plan for
this row. Attribute the write, create and removal paths to their shared
verification, publication and retirement work before choosing a change.

Profile evidence SHA-256:
`e37714a8c13c858cf52e4d072af60e1d993a82c255315a9b04e358d31dd50d0d`.

#### Measure native mutation phases across the whole row

The installed `aaf6e1b43` kernel did not register tracefs. A new guest
kept the signed CLI and the pinned test but built Linux and the VFS
module from the same Git tree and locked inputs, enabling `FTRACE`,
`KPROBES` and `KPROBE_EVENTS` in the kernel config. No TideFS source was
changed; the kernel and module **are not the signed package binaries**.
The diagnostic build used no network or substitutes during compilation.

One fresh virtio member ran `generic/001` to completion in 91.186 s.
The upstream row passed and its runner unmounted the filesystem. Native
entry and return probes classified operations on that mount, not other
syscalls by the same programs. All 4,428 mutations returned success; each
ran one plan, one publication and one installed readback verification.
There were no missed probe hits or trace-ring overruns. A separate pass
over the sealed raw trace found no overlap between mutation spans and
none between the three phase spans within or across operations.

| Native operation | Count | Plan (s) | Publish (s) | Verify installed state (s) | Member sync calls / seconds within publish |
| --- | ---: | ---: | ---: | ---: | ---: |
| Grow | 2,316 | 20.938 | 7.400 | 15.409 | 4,672 / 0.801 |
| Create | 1,038 | 8.373 | 3.995 | 7.777 | 2,097 / 0.349 |
| Unlink/rmdir | 894 | 10.608 | 2.473 | 7.010 | 1,800 / 0.301 |
| Rename | 180 | 2.229 | 0.204 | 1.557 | 360 / 0.061 |
| Total | 4,428 | 42.148 | 14.072 | 31.753 | 8,929 / 1.513 |

The row used grow, not the native in-place write or file `fsync`
entrypoint. Plan and verify occupied 73.901 s out of 88.168 s in
`mutate`. Member sync is already included in publish; it is not another
1.513 s. The probe does not isolate hashing, namespace decoding, block
reads, or rotation within those phases. It cannot price a physical
flush or an equal-durability ext4 transaction. Keep this finding separate
from the paired exact-package runs above.

| Guest artifact | SHA-256 |
| --- | --- |
| Exact package tracefs availability check (stopped before the row) | `9b9de3d1291d657f68f4f43afcc55073c57e1a00d330302df3b7e325349888ce` |
| Diagnostic build checks | `1fd88487d33df3f2296424d6e48b2bb4de31df0bf2349327a9230284af447c56` |
| Diagnostic row checks | `484dc22757c5f670436e81e2993684b296ed3c324b71977c0a5a7201c7d3531c` |
| Uncompressed paired probe trace | `4c99fef0b0748b273af08773c2ba9053ec8a9e124879ad555bab3c592e7bccd2` |

#### Separate the envelope, namespace and rotation costs

On the same diagnostic kernel and module, another fresh member ran the
pinned row in 91.020 s, then unmounted. All 4,428 native mutations passed
with the same counts as above. The nested probe trace had no drops,
missing returns, or overlaps across mutations. Each call had exactly
one predecessor and one successor envelope check.

| Non-overlapping time at each level | Before selection (s) | After selection (s) |
| --- | ---: | ---: |
| Whole plan / installed verification | 42.092 | 31.638 |
| Envelope verification (inside the first row) | 29.015 | 31.538 |
| Namespace load (inside envelope) | 25.865 | 28.359 |
| Manifest check (inside envelope, outside namespace load) | 1.315 | 1.339 |
| Final graph check (inside namespace load) | 0.034 | 0.034 |

Publication took 14.099 s. Eighteen rotations (nine grow, six create,
three remove) spent 7.899 s inside publication and reached 0.784 s for
one grow. The rotations accounted for 54 of 8,929 member sync calls
and only 0.010 s of their 1.519 s of residence. Reusing the frontier took
0.154 s across 4,409 operations, outside the two envelope walks. These
figures price the running code in the diagnostic guest, not physical
storage wait, and nested entries are not additive. The namespace span
includes selected inode and directory frame reads, page reconstruction,
and file-layout and content handling. Replaying all 8,856 paired
namespace spans from the raw trace lets the final graph check mark the
boundary. Source and module disassembly agree: selected inode and
directory loading precede that check, and file-layout, content and
symlink handling follow it. The intervals include their loop and
allocation overhead, so they are not timings for member I/O alone.

| Namespace segment | Before selection (s) | After selection (s) |
| --- | ---: | ---: |
| Entry through the start of the final graph check | 8.901 | 9.036 |
| Final graph check | 0.034 | 0.034 |
| Graph-check return through namespace return | 16.930 | 19.289 |

The latter span occupied 36.219 s. Grow showed the largest increase
across selection (7.418 s before, 9.761 s after); create, remove and
rename kept paying for these checks even without growing file data.
This split uses existing probe boundaries; no extra run or speedup is
claimed. It does not distinguish file layout reads, placement receipts,
actual body reads or reuse of checked resident content from each other.

| Guest artifact | SHA-256 |
| --- | --- |
| Expanded probe plan | `e9fe4b842d410e4e96a3f1b8ca7dd0949350649e9fb7c16f82c293b629bb43d5` |
| Expanded row checks | `a7cb3bdf04edb8c1825845a385ec6271aca86d6f4a7fd7eb7c88567b6046f093` |
| Uncompressed paired probe trace | `df65052bedce7ccafaa4eeba9f96babe7b5677062a3c85e81261e7338664afbb` |

#### Screen native EOF write width against the full row

For the two retained `aaf6e1b43` diagnostic traces above, pair each `grow`
entry and return by task ID and monotonic timestamp. Calls did not overlap,
and all 2,316 returned success in each trace. Each of the 1,000 `cp` tasks
performed one copy in the pinned row. The 36 `fill` tasks seeded one file
apiece via a buffered stream; their largest file took 250 growth calls,
not one large write divided by TideFS. The trace has no requested byte
counts, so it cannot identify exactly which copy writes hit the 128 KiB
limit.

| Diagnostic row (s) | `cp` growth calls / residence (s) | `fill` growth calls / residence (s) | Copy residence beyond fastest call per task (s) |
| ---: | ---: | ---: | ---: |
| 91.186 | 1,555 / 38.039 | 761 / 5.842 | 16.153 |
| 91.020 | 1,555 / 37.990 | 761 / 5.854 | 16.143 |

Charging one current fastest `grow` per copy and giving the other 555
calls zero cost is deliberately favorable to a wider request. It prices
only removal of measured copy-call residence; it is not a prediction of
how a larger edit, allocation or rollover would behave. Even setting
*all* measured growth residence to zero leaves more than 47 seconds in
each diagnostic row, including create and removal. Do not compare the
result as a new timing pair against the separate 3.46-second untraced
ext4 run. No runtime change or new benchmark was made. This rules out a
cap-only increase as the parity plan, not using wider writes as one part
of a shared redesign.

#### Warm body does not authorize stale file layout or placement

The exact signed `aaf6e1b43` CLI, kernel and VFS module ran this check
on an isolated 128 MiB scratch member. The fixture read `other/guard`
before each mutation and changed one byte in the selected sparse layout,
its own placement receipt, or the guard's file body, in separate arms.
The layout and chunk identities came from the selected root's manifest;
the receipt names the same layout key. The source of the rename was a
different file in the root directory. These were injected member faults,
not physical media failures or a benchmark.

| Fault | Warm native rename | Cold native admission before repair |
| --- | --- | --- |
| Selected `VFSCMAN2` layout | `EUCLEAN`; no media change | `EUCLEAN` |
| That layout's `TFSPRC3` placement receipt | `EUCLEAN`; no media change | `EUCLEAN` |
| Selected `VFSCHNK1` body, with exact bytes already resident | Acknowledged rename; source inode preserved | `EUCLEAN` |

The first two arms kept the source name and open inode, with destination
absent. Their whole-member hashes matched the damaged images after the
refusal and matched the original image after restoring only the bad
byte. All three cold refusal boots left the member unchanged. Restoring
only the body byte after the acknowledged rename left the new name and
both exact payloads recoverable through cold native and FUSE read-only
mounts without modifying the member. This does not admit a cached layout
or receipt as a substitute for checking those selected bytes. It also
does not show that a warm body would be usable through a fresh mount.

Checked guest evidence SHA-256:
`87146e9fe8015c08285adad174c718c2cdb626eb56da512ea05e87d60bcc7ab5`.
The first attempt stopped while unpacking the fixture, before any boot;
the successful run appended a new initrd layer and verified the exact
CLI and module in each guest.

#### Distinguish verifier readback from a device read

On the exact disconnected `837133f1f` CLI, Linux 7.3.8 and native VFS
module, FUSE seeded a regular file and an unrelated two-grain sparse file
on a disposable 128 MiB virtio member. The clean native writer opened the
source, verified the sparse bytes, renamed the source, and synced the
parent directory. After QEMU process kill, all three raw selector copies
agreed at generation 9 (predecessor 8). The unrelated layout had the
same record and receipt positions in both. Fresh read-only native and
FUSE boots found the original inode and exact bytes at its new name,
found no old name, and left the entire member unchanged.

The QEMU trace saw reads of the 4 KiB regions containing the retained
layout and its placement receipt during admission. After the normal
selector writes, it saw no further device read before the acknowledged
rename and directory sync. The native publication readback and subsequent
namespace verifier use buffered member reads here; all checks may run
without a new lower-device observation. QEMU `cache=none` does not bypass
the guest block page cache. Do not arm a lower `blkdebug` sector error
and count its mere configuration as testing the post-selection verifier.
A diagnostic fixture needs a precisely placed read error or verified cache
eviction at that stage, plus evidence that the unaffected control and
the post-effect fence were both exercised. No late fault was executed in
this clean control, and it establishes neither a physical reread guarantee
nor power-loss behavior.

Checked guest evidence: `exact-837133f1f-native-late-layout.tkqTa8`.
Boots, trace, inputs and member images SHA-256:
`8da1b9ffa33bf72629ca9cc72cca8feb373c5fe26c6d1bf7e6176a54ec0138d7`.
Extracted CLI/module and kernel checklist SHA-256:
`2d01c39d03259128407aa61ae3621fa84c2e23bd1802b06ac32f58f30e4f2c2a`.

#### Hold a writer across native replacement rename

On the exact `2259ce6ea` runtime, an ordinary native replacement over a
clean one-link regular file with an `O_RDWR` handle returned
`EOPNOTSUPP`. Both same-directory and cross-directory cases kept the
original source and victim identities, bytes and full member. Cold native
VFS and FUSE agreed. On stock ext4, both replacements succeeded; both
old descriptors still referred to the victim with zero links.

Rebuilding only the VFS module and using the same installed CLI and Linux
7.3.8 kernel matched ext4 in both replacements. After syncing the parent
directories, an overwrite, shrink, write after a gap, `fdatasync` and
`fsync` on the victim changed the old descriptor's view but not the new
name or any member byte. A second held descriptor saw the detached bytes.
After a VM cut, both read-only carriers found the moved source at the
destination, the old source name absent and both parent sentinels intact.

The `--cross-rename-only` regression also checked vacant and replacement
moves on inline and indexed directories. With a first-normal-selector
write error the rename, both directory syncs and the victim's admitted
`O_DSYNC` overwrite and `fsync` returned `EIO`. The two normal selectors
stayed at the predecessor until recovery; damaged staged media refused
repair, and an intact repair recovered the exact successor through both
carriers. The first fault fixture attempted a plain overwrite while the
file was still linked and hit the write-profile refusal instead of the
fence; the corrected run used the admitted profile. No publication or
recovery order changed. Pending ranges, victims with additional links,
and detached append and mappings are outside this result.

| VM102 evidence | SHA-256 |
| --- | --- |
| Exact-package baseline, `native-replace-held-fixture.AJsyq6/baseline-fixed` | `8fdefb5f4d06cb60da71ed86602f901ead7296800fe2bb81d3251743318c6cbd` |
| Candidate live checks, `native-replace-held-fixture.AJsyq6/candidate` | `4623e0fb0e6c172ae297d33ee5b460916ee19a7a477b670455da409c2e0944d9` |
| Selector and handback regression, `native-replace-held-regression-retry.BiZ96f` | `868caac845d81c0c30be65f8a87aaf54fa8e4de2f2a87aea912b6390fe64a09f` |
| Module stage, `native-replace-held-build-retry.nokU6A` | `ac8df7e883b4ed8e2655a8f87a76c033297f6c7dd0dda070974deec93242fbb6` |
| Namespace suite log, same stage | `3b1bf28896943bb32280e008a97c731f9bf9062b1e908d83597c9bb4e2101140` |

#### Preserve a second link during native replacement

On installed `a67641d92`, replacing a regular file with two names through
ordinary native VFS returned `EOPNOTSUPP`. Both the same-directory and
cross-directory attempts preserved all names, both inode identities, and
the entire member. The installed native and FUSE cold readers agreed.
Ext4 completed both replacements and preserved the displaced inode at its
other name, with one link. Its open writer could still commit new bytes.

The rebuilt VFS module, booted with the installed `a67641d92` CLI and
Linux 7.3.8 kernel, matched ext4. The destination selected the moved
source. The original victim descriptor and the surviving alias still
referred to the same inode with one link. A synchronous overwrite through
the descriptor changed the surviving alias, not the destination. After
abrupt stops, both cold carriers recovered the two exact inode identities
and file contents. The same- and cross-directory comparisons each ran
seven boots on the stock and rebuilt arms.

The `--cross-rename-only` regression ran 88 boots. It compares vacant,
last-link replacement and surviving-link replacement with inline and
indexed directory tables. In the surviving-link cases, an acknowledged
rename advanced the displaced inode's `ctime` without changing its `mtime`.
First-selector write errors fenced directory sync and the old writer.
Cold read-only native VFS still observed the predecessor without changing
the member. Ordinary media damage to the prepared victim inode prevented
repair without changing the member. Intact repair exposed the same two
inodes and their exact link counts to both cold carriers. These are VM I/O
faults, not physical power cuts or an integrated performance result.

`NativeLinkedVictim.v` checks the exact surviving link update and held
identity, an isolated subsequent linked edit, the unselected predecessor,
and the exact-repair requirement. The namespace checker checked 242 closed
theorems and matched the production expressions. The model assumes the
repair verifier establishes graph equality; it does not prove the bytes
persisted by a device.

| Guest b851 evidence | SHA-256 |
| --- | --- |
| Stock and ext4 checks (`native-replace-alias-fixture.CiTCcn/baseline`) | `186509353def9826227885e48cd39dc452580f73fc530e8d19965ecdfa9f82a3` |
| Rebuilt module (`native-replace-alias-build.nJYOwt`) | `151c09e81c74392fb3734d018261f2f1b48ca6a8dd310edbf180abeff6d42cbb` |
| Rebuilt and ext4 checks (`native-replace-alias-candidate.CYHkck/success`) | `c1227a6f112c4f5398477c32077fcfb4adc46b6855c77e310f74837edd27752d` |
| Recovery checks (`native-replace-alias-regression.tEqBl8`) | `21915b42d1367f40871407675e9698d0fffd3b00679f7e24152a0a96ac52dfed` |
| Namespace checker log (`native-replace-alias-proof.aYyL0x`) | `f671968524d81609e3ed76e290f983de3c0af470abef1a6463d552f447a44461` |

#### Move a directory to a vacant name

The exact installed `2280cfd4a` control returned `EOPNOTSUPP` for a move
within one parent and for a move to a different parent, without changing
the member. Ext4 completed both moves and reopened the same directory
and files after the VM was killed. A move into the subtree returned
`EINVAL` in both carriers.

`run.py --directory-move-only` tests both moves with inline and indexed
parent and subtree tables. It checks a held directory FD, both `..`
relationships, inode numbers, exact file bytes, unchanged neighbors and
parent link counts. `RENAME_NOREPLACE` on an occupied name gives `EEXIST`.
The moved inode and its directory header advance together; unchanged
subtree rows and indexed pages retain their identities. The old and new
parents and the moved inode publish through the existing root and witness.

After acknowledgment, abrupt QEMU stop preserves the move for cold
native VFS and read-only FUSE. Failing the first normal selector write
returns `EIO` and fences subsequent lookup, stat and both parent directory
syncs. Cold native read-only admission sees the old tree without writing.
Writable repair rejects a damaged staged subtree header with `EUCLEAN`,
without altering the member; it seals the intact plan, and both cold
carriers then see the exact moved tree. Neither cold carrier writes to the
sealed member. The selector-fault move uses `RENAME_NOREPLACE` with a
vacant destination.

| VM102 evidence | SHA-256 of check manifest |
| --- | --- |
| Installed TideFS and ext4 initial controls, 14 boots | `9cbec820c7e63519e86015ad23c3677c18e645971955d61aa22a7a98216a3b4e` |
| Patched module and ext4 controls, 14 boots | `f5aba26c5c394aae68fd57cbdcbde5fb6e7f9843a5b544c55195d3b2b6504e93` |
| Checked-in directory move matrix, 44 boots | `a07fe52d9f2ef760e67169f7e3a8cf6ea7c4ca2051e252db3385374d8ed88f18` |
| Existing regular-file rename and alias matrix, 132 boots | `e30ec94c0478c1ecaecbbbec38140681e2c9ceadd91c68d5a81f8178c80558d8` |
| Native module build and staging | `551d9b47b93af74bc097125a5fbc52512999e4b34c2736c8b352ae3c07a4dc44` |

The `NativeDirectoryMove.v` model checks ancestry exclusion, link-count
transfer and subtree identity (five closed theorems before the carrier
change; 255 in the full namespace check). The tests above use the
`2280cfd4a` packaged kernel and CLI with the changed VFS module. They do
not qualify directory replacement, exchange, electrical power cuts, or
performance parity. The native `generic/001` and matched OpenZFS misses
remain open; the move still verifies and publishes the ordinary root.

#### Replace an empty directory in native VFS

On the exact `03c27721c` package, ordinary same-parent and cross-parent
rename returned `EOPNOTSUPP` for directory replacement, with no change to
any member byte. The pinned ext4 control replaced the empty directory,
returned `ENOTEMPTY` for a nonempty one, and returned `EEXIST` for
`RENAME_NOREPLACE` on an occupied name. The displaced directory stayed
open with zero links but could no longer be used to create children.
The source inode and subtree survived abrupt stop and cold reopen.

The native writer now uses the existing root and witness to publish both
parent edits, the source inode and directory header, and the removal of the
empty victim together. A held victim keeps its own inode, with zero links;
it never resolves to the new directory at that name. Parent link counts
reflect the removed victim and the moved source. No storage format changes.

`run.py --directory-replacement-only` covers both parent relationships with
inline and indexed tables, live retained handles, and cold native VFS and
read-only FUSE. It checks refusal without writes for nonempty victims and
`RENAME_NOREPLACE`. It also fails the first normal selector write, checks
that the mount fences instead of acknowledging the rename, and confirms that
a read-only reopen sees the old state. A damaged prepared subtree header is
refused without writes; writable recovery seals only the exactly reproduced
plan. Native VFS and read-only FUSE then observe the same new namespace.

| VM102 evidence | SHA-256 of check manifest |
| --- | --- |
| Exact-package and ext4 baseline controls, 14 boots | `02085f1834fb90a8d79d39526952c838ae7d61fd5b4747ac0386911d42a0e514` |
| `NativeDirectoryReplacement.v` proof and namespace checks | `a1bae3eef06a0d7f7f019491913f3bd7fbf3a554cde32530b5a07cc8dc30c175` |
| Native module build and staging | `373e0fd1a0fbca15e3c0cc270bba022a9aa45fb358c437e02f0cae49cd2ce619` |
| Candidate replacement (44), vacant move (44), and regular-file rename (132) boots | `660f6a6127705a4f9b4e89790494718f15bee8dab737b7b4114a9c174fd6c7fa` |

Six replacement theorems closed before the carrier change; the full
namespace check verified 261. The boot matrix used the exact installed
`03c27721c` CLI and kernel and changed only the VFS module. It does not
qualify an install of the new source revision, exchange, electrical power
cuts, or performance parity. The existing native xfstests and matched
OpenZFS performance failures remain open.

#### Native exchange baseline

On December 19, 2026, the exact `802936265` bundle installed into an
empty disconnected Nix store on VM102; the CLI, kernel and module hashes
matched the [package record](../offline-transfer/README.md#installed-native-directory-replacement-on-802936265).
The receiver mounted the store read-only and used Linux `7.3.8` on both
carriers. The test exchanged two regular files, a directory and a regular
file, or two directories; it ran each pair in one parent and across parents.
Each directory had a child directory and a file with known bytes.

Native VFS refused the six valid `RENAME_EXCHANGE` calls with `EOPNOTSUPP`.
Every selected record and member byte stayed unchanged. Cold native VFS
and read-only FUSE agreed on all original inode identities and file bytes.
Ext4 exchanged both bindings, kept open descriptors on their original
inodes, and updated the moved directories' `..` and parent link counts.
After both parents reported `fsync` success, the VM was killed. Cold ext4
recovered the same swapped names, inode numbers and nested bytes. Both
carriers returned `ENOENT` for a missing destination and `EINVAL` when
asked to exchange a directory with its own child.

The 42-boot evidence is `native-exchange-baseline.TMab3I` on VM102;
its check manifest SHA-256 is
`a546bd0d7d9a3a1867abe73ee04d1b2b786bc092007bd799df2d96cd56f880e6`.
This reproduces missing native behavior. It does not qualify TideFS
exchange recovery, electrical power cuts, or performance.

#### Native exchange and cold repair

Pass `--exchange-only` to run the exchange matrix instead of the full
fixture. It tests regular/regular, directory/regular, directory/directory,
and regular/symlink pairs within one parent and across parents, with both
inline and indexed parent directories. The two original handles and the
unrelated guard must keep their inode identities and contents. Moved
directories keep their children; `..` and the parent link counts must
reflect the swap. Each live boot gates the exchange on byte-for-byte
member equality after the missing-name, cycle, incompatible-flag, and
same-inode cases.

The acknowledged arm stops QEMU after both parent syncs. The prepared
arm fails the actual first normal selector write, checks that the live
writer is fenced, and cold-opens the unchanged predecessor read-only. A
copy with a damaged staged inode must refuse writable repair without
changing any member byte. The intact copy must repair to the complete
swap. Both arms cold-open the same selected result through native VFS
and read-only FUSE without any further writes.

The native bridge and planner use one namespace transaction with both
bindings verified. No inode allocation, new wire tag, or extra selector
is needed. Cold repair reconstructs the swap from the predecessor and
checks the entire staged graph before sealing. Namespace recovery must
run before timestamp replay: the first candidate incorrectly tried to
interpret the last inode as a standalone timestamp update, and refused
intact prepared exchange.

`NativeExchange.v` models the two-name transition, preserved inode state,
parent counts, ancestry refusal, and predecessor-or-complete recovery.
All nine theorems closed; the local-namespace entry point checked 270
closures. The model assumes correct ancestry and exact validation of the
prepared graph; it does not prove the bridge or storage I/O.

Against the exact installed `802936265` CLI and Linux `7.3.8`, only the
native module was replaced for this development check. On VM102 the
16 arms completed 176 QEMU boots in `native-exchange-retest.w7tNHF`;
its checked manifest SHA-256 is
`afae503c43fe1dd22444ade608b87266ac0d421fc80c4717085f384d06120764`.
The candidate module SHA-256 is
`9da8fd409e5cae27ff677363b5d3a07fa4d06d78e311bef629a36ca5529f0645`.
The repository entry point repeated all 176 boots in
`native-exchange-entrypoint.NlUTsa` (manifest SHA-256
`b03e0b38a5b6718e0a6b260a38b854410135101dc1d8a872134cf093ecb9ba87`).
The same candidate passed 253 regression boots: 44 directory replacement,
44 vacant directory moves, 132 cross-parent rename and alias cases, 21
`rmdir` cases, and 12 explicit timestamp cases with cold repair. The
regression manifest in `native-exchange-regressions.A7MBzm` is
`4bbd86a7374bd54bf78ef14d10861d610ab606a52f837e3edd6946eae0d3a19c`.

This covers ordinary named native exchange and read-only handback, not
FUSE-origin exchange, concurrent pending range grants, other storage
profiles, electrical power cuts, or performance.

#### Move one source hard link in native VFS

On the exact installed `c53ee0998` build, moving one of three names to a
vacant destination within or across directories returned `EOPNOTSUPP` and
left the member unchanged. Ext4 completed both moves while a writable
file descriptor held the source. Same-inode rename was a no-op on both;
`RENAME_NOREPLACE` refused the occupied alias with `EEXIST`.

Rebuilding only the native module against the same stock Linux `7.3.8`
made both moves succeed. A write through the descriptor opened before
rename reached the member. After immediate VM cuts, cold native VFS and
read-only FUSE both observed the exact original inode, three surviving
names and the new bytes; the former source name was absent. The matched
live/cold fixture ran 14 boots per arm, including ext4.

The `--cross-rename-only` regression ran 132 boots: 88 existing rename
controls and 44 source-alias boots covering both parent layouts with
inline and indexed directories. An error on the first normal selector
write fenced directory sync and writes through the held source. Cold
read-only native VFS saw the predecessor; a damaged prepared directory
entry prevented repair without changing the member. Intact repair moved
only the requested alias and both cold carriers saw the same exact
bindings, inode and contents without changing the member. The FUSE
read-only check uses the mountinfo access field, not the daemon's mount
message or filesystem-specific superblock options.

[`NativeAliasMove.v`](../../proofs/local-namespace/NativeAliasMove.v)
checks the preserved source identity and link count, uniqueness of the
added and removed name, and recovery conditional on exact graph
verification and selection. The full namespace checker found 245 closed
theorems and matched the production expressions. The model assumes old
bindings predate the successor and does not prove page traversal or
physical persistence. These checks cover local module behavior, not
physical power loss, performance or a new integrated package.

| Guest b851 evidence | SHA-256 |
| --- | --- |
| Installed baseline and ext4 checks (`native-rename-source-alias-fixture.Lry9yx/baseline`) | `9c5382445fc32b74996c002d0e538bc8a3e0140435811c49c2dba0c4bb811394` |
| Native module build checks (`native-source-alias-build.bxw4mM`) | `f1b21d57e68df736cb295ec5b99e88bb23e909ecfa67b1e5a71fcd5c4c697a9a` |
| Rebuilt module and ext4 checks (`native-rename-source-alias-fixture.Lry9yx/candidate`) | `bfcf0294ff923d96afeaee407030790f13171426e5e0310b470fc6a79ac2880c` |
| Selector and cold-recovery checks (`native-source-alias-cuts-repeat.KCtWVa`) | `5078dbb68d114275e492702e1abf90276deb11fbb4d60889357d9054bb247a74` |

#### Hold a writer across the last native unlink

On the exact `c96ff5bd4` install, use a small file written and fully synced
before opening two descriptors. On the ordinary named native mount one
`O_RDWR` descriptor makes `unlinkat` return `EOPNOTSUPP` (95). Both held
descriptors and a fresh lookup retain inode 2 and its original contents.
A QEMU process cut leaves the entire member and all selectors identical
to the seed. Cold read-only native and FUSE both recover the original.

On the same stock Linux 7.3.8 kernel and virtio disk path, ext4 unlinks
with the writer still held. Writes, truncate and sync on the old
descriptor leave the same-name replacement untouched. After the cut ext4
replays its journal and finds only the acknowledged replacement. An
ordinary native control with two read-only descriptors also permits last
unlink and retains the old contents with zero links. After recreation
and a cut, stock native and FUSE both find only the replacement inode 3
and exact new bytes, without modifying that member. These ten guest
boots distinguish a missing writable lifetime from a durability failure.
The earlier `NativeDetached.v` implementation evidence used a different,
bounded native mount, not the ordinary range-writes mount used here.

The fixture used the installed kernel and the CLI and VFS module from the
checked handback initramfs. VM102 evidence `c96ff5bd4-native-held-writer.eOxlkg`,
check-list SHA-256:
`01a7e21df2468c268b277f49bd8b26f40ca5e8802754cf22af83ae0b8140c266`.
The failed initial runner parsed no test and booted no guest; the final
runner produced the checked results above. This is not a physical cut.

With the rebuilt ordinary VFS module, a clean last unlink publishes the
removal before marking the inode detached. Only the already-held writers
can change its bytes. The first edit materializes the pinned bytes;
replacement allocation counts both old and new backing against the
32 MiB detached budget. Edits and descriptor sync do not publish a root.
Last inode eviction drops the pin. No on-disk format changes.

The matched candidate fixture checks `pwrite`, shrink, zero extension,
a write after a gap, oversized resize refusal, relink refusal, and both
file sync calls. A second held descriptor sees the edited bytes and the
replacement retains a different inode and its own bytes. Between the
namespace sync and the VM cut, all detached edits and syncs leave the
128 MiB member byte-for-byte unchanged. Cold native and FUSE see only
the replacement. The alias regression adds four clean-writer cases and
four pending-head refusal cases (same/cross-parent, inline/indexed);
the latter check the whole member before and after the refused syscall.
The final-link regression keeps both descriptors open across the selector
write fault and verifies both see the live fence. It also checks cold
predecessor/repair, damaged prepare refusal and native/FUSE handback.
The first regression invocation finished its four alias groups but
stopped at the old final-link fixture's refusal assertion; the corrected
final-link cases were run separately.

| VM102 evidence (rebuilt module, installed CLI and kernel) | SHA-256 |
| --- | --- |
| `ordinary-held-writer-build.IkSZZy` inputs and build outputs | `5553fd6939d80fd2560818032ec2c07ee8b823a0ad3a757535c642ea0a204c5c` |
| Rebuilt VFS module | `39d52b03d889c70dff4978dfecfb724c12b0107d7fd02e0d40415daf637a6162` |
| `ordinary-held-writer-live.6JoFXi` matched history, 10 boots | `fabadd2133ed79967891f6949e66ca4d5f076aac6d5626fb158938e231d4ceac` |
| `ordinary-held-writer-regressions.ehKP5W` alias groups, 152 boots | `7143b7e041f5e8245c08fd24a1639b72981e9dfce47adb3eac8504838a3a1977` |
| `ordinary-held-writer-final-link.PpDe5S` corrected final-link groups, 20 boots | `4fd721d765ef5381518ddd8864b9795e12b56d328a78608e7c69116dff34bb46` |
| Local namespace proof suite, 236 closed theorems | `54614dbbc390b633431c1f885979cf6abbaf62a11048cbb68177353b97ed1a68` |

This covers the rebuilt module, not a fully rebuilt installed package,
physical power loss, or performance.

#### Inject a member-read error after selection

A private VFS module used the exact `837133f1f` source and stock Linux
7.3.8 kernel. Offline Nix rebuilt only that module; it did not rebuild the
kernel or CLI. The probe scoped the fault to the task performing original
installed-state verification, after original publication and selector
readbacks. It failed each read intersecting one selected byte, including
the retry from a whole-frame read to separate reads, and left all other
I/O and checks unchanged. There was no fault during predecessor planning,
no member write from the probe, and no diagnostic code in the stock cold
readers. The stock binaries and module were used for the seed and cold
controls; the three live arms used the private module.

| Live arm | Post-selection read errors | Same mounted writer |
| --- | ---: | --- |
| Unmatched byte | 0 | Rename and directory `fsync` succeeded |
| Unrelated sparse layout | 2 | Rename, directory `fsync`, and later `mkdir` each returned `EIO` |
| Its placement receipt | 2 | Rename, directory `fsync`, and later `mkdir` each returned `EIO` |

All three QEMU processes were killed with the writer still mounted. All
selector copies already named generation 9, birth 215, from predecessor
generation 8, birth 200. Native VFS and FUSE read-only boots both recovered
inode 3 at the destination, exact source and sparse-file bytes, no old
name and no later `mkdir` entry. Both readers left each member unchanged.
The failed rename reply did not undo an already selected successor.

On clones of the two failed-reply members, persistently changing one
byte in the selected retained record made both stock readers refuse
without moving the selectors or writing any other byte. Native refused
mount on the corresponding checksum failure. FUSE refused the named
layout mount without direct-device fallback; the damaged receipt refused
Pool import itself. Restoring only the altered byte restored the whole
image hash. Both stock carriers then recovered the exact successor again.
These are 17 successful diagnostic, refusal and handback boots, not a
physical power cut or evidence that the publisher performs an uncached
read. Two earlier refusal-wrapper attempts stopped on different expected
FUSE refusal diagnostics; the final wrapper requires both distinct
refusal stages instead of accepting any failed command. An earlier live
attempt stopped after its clean control because console log filtering
hid the probe; the successful wrapper reads the guest kernel log.

Checked guest evidence: `native-late-read-probe.7nlXCJ`.

| Evidence checklist | SHA-256 |
| --- | --- |
| Probe sources and offline module build | `2357cbd42d6f0426b632224e85fc0704fdbcf9e163f8d8a3885d648f0220fbaa` |
| Live faults and stock handback | `fd17cd944a16ebe1d0c5e7285662d300053b4d14d1c235c8a868a8c1660cec8c` |
| Persistent damage refusal and exact restoration | `207b117628ac35e6dcaca9015564c749709214687491017c18e903f0d8f3ee94` |

#### Price native read windows against full mutations

The pinned native `generic/001` workload passed and unmounted in a
same-source diagnostic build, not the signed kernel. An uninterrupted
read trace overran both CPU rings and was rejected. The replacement
run froze 23 short trace bursts and checked the file against each ring's
entry count with no recorded overruns or drops. An independent reduction
agreed on 312 complete successful mutations (80 creates, 174 grows, 46
unlinks, 12 renames) and 1,186,046 complete member-read calls. Operations
cut by a sample boundary are excluded. This is not a census of all 4,428
operations in the workload, or a time estimate for physical reads.

The table combines pre-publication planning and post-publication
verification. The trial schedules retain every requested byte, never
combine observations across mutations, stages or sides of publication,
and allow at most 25% uncovered bytes per bounded window. The greedy
4 KiB schedules see all the offsets in their group ahead of time; the
sorted schedule additionally ignores the existing issue order. Neither
schedule proves that a live reader can know those offsets before
checking earlier frames. Cells cap coalesced windows; a baseline request
larger than the cap is left alone.

| Scoped requests | Member calls | Greedy 4 KiB, issue order | Greedy 4 KiB, sorted | Greedy 64 KiB, sorted |
| --- | ---: | ---: | ---: | ---: |
| Inode and directory structure | 346,906 | 173,904 | 84,530 | 83,884 |
| Selected file layout and receipt | 320,576 | 160,288 | 80,144 | 80,144 |
| File content beyond layout | 378,846 | 252,714 | 252,254 | 252,142 |
| All namespace requests above | 1,046,328 | 586,906 | 416,928 | 416,170 |

Layout made exactly two index-header and two small-frame reads per
observation. Beyond layout, 252,162 index-header calls and 126,112
small-frame calls dominate, and sorting helps much less. Across all
three rows, sorted 4 KiB windows reduce 270,767,509 requested bytes to
226,770,709; increasing the cap to 64 KiB saves only 758 more hypothetical
calls and reads slightly more bytes. Exact duplicate ranges account for
only 1,045 calls within the namespace groups: overlapping header and
frame coverage, not repeat reads of identical ranges, explains most
opportunity.

Within the 312 complete operations, the enclosing mutations accounted
for 5.717 s. All member-read calls within them accounted for 0.456 s
(8.0%); layout's calls accounted for 0.121 s inside 1.185 s spent in
layout. These times are inclusive, nested probe durations. Removing
all measured time inside the read boundary would not remove the other
work, including framing, authentication, decoding, allocation and
publication. This trace does not apportion that remainder among those
causes and does not price any change to the format or durability.

Checked capture SHA-256:
`ddb6a7e6b2487d08ade63feeb8f39de6b801f013848d470c9589adfe0dc3fa30`;
independent reduction:
`848c8e43dd1145e7c323d933809565d6a1fa89f224259ec35f13e099defff1fd`.

#### Identify native validation compute

A separate run of the same diagnostic `generic/001` kernel and module
used a 2 ms software CPU clock on each of two vCPUs. The test passed in
93.630 s and unmounted cleanly. The sampler checked 92,810 kernel samples
against the per-CPU totals and rejected lost or throttled records. Count
leaf instructions to identify where CPU was sampled; these counts do not
measure time waiting for I/O, predict removable wall time, or qualify the
signed package. The 48,339 samples without a matching mutation frame are
not included in the attribution below.

| Closest identified mutation scope | CPU samples | BLAKE3 compression leaf |
| --- | ---: | ---: |
| Selected file layout | 9,260 | 5,899 |
| Content beyond layout | 10,164 | 5,954 |
| Other namespace work | 9,349 | 6,020 |
| Rotation | 4,051 | 3,021 |
| Other attributed mutation work | 11,647 | 8,443 |
| Total | 44,471 | 29,337 |

A second reduction reproduced the compression counts. For layout, the
verified production record transcript was the first non-BLAKE3 ancestor
on 2,900 compression samples; the analogous counts for content beyond
layout and other namespace work were 2,874 and 3,057. The source and
module disassembly show that native code derives the same public domain
key again when starting the two production transcripts, and derives the
payload-checksum context on each call. Checking the exact call sites and
callee on the captured stacks identified 3,246 samples at those context
setup sites (7.3% of attributed mutation samples). This excludes calls
whose stack did not establish the needed identity. Not every use of the
generic one-shot helper is a fixed record-domain call. These results do
not justify reusing an on-media verdict or substituting a weaker digest.

Checked capture SHA-256:
`f52b7172a71194b18f99e855dd081126e9d1fd76bb12d52acbfc784fec741d42`;
independent parent attribution:
`4cfc6d5ef53efc7d1aa886f8d9d64211ca0b7e2b20f16a62d28ff40645b8cb43`;
exact call-site analysis:
`39e17778162cd35f9393502d2ab6ded4621dd0ad49caf448c65c6659c43ba099`.

#### Reuse the production hash prefix without changing the frame

The trial uses the same diagnostic Linux kernel and packaged CLI as the
control, changing only the native module's record digest setup. It computes
keys for the existing fixed public domains at compile time. Within one
record observation it forks the pending 60-byte prefix into the payload
transcript and resumes the original prefix for the record transcript.
Header, body, footer, checksum, selected receipt and publication rules
stay unchanged. It retains one heap frontier; disassembly shows the
production-digest function's local stack reservation grows from 344 to
504 bytes, not a second frontier. No check is hoisted across publication.

The extended `SharedRawRecordDigestPrefix.v` model checked prefix and
refusal equality and the empty-frontier boundary. It assumes matching
context keys and does not prove Rust or BLAKE3. An offline executable
compared the exact extracted kernel functions to the old functions and
pinned userspace BLAKE3 across 1,225 fork/resume cases and 105 framed
comparisons, with changed-header, footer and checksum controls. The
mounted fault check separately refused selected layout and layout-receipt
damage with unchanged member hashes. A fault confined to an already
checked resident body allowed the warm mutation but refused cold
admission. After repair, cold native VFS and FUSE both read the selected
state. These are isolated guest faults, not physical power cuts.

| Paired `generic/001` run | Control (s) | Trial (s) | Time reduction |
| --- | ---: | ---: | ---: |
| 1 | 91.034 | 85.119 | 6.50% |
| 2 | 91.168 | 84.936 | 6.84% |
| 3 | 90.783 | 85.453 | 5.87% |
| 4 | 90.926 | 85.805 | 5.63% |

The order alternated between control first and trial first. All eight
runs used fresh members, passed the pinned row and left no test mount.
The median paired time reduction was 6.18%. These diagnostic VFS results
clear the trial's 5% selection threshold, not the product performance
gate. The signed package's ext4 comparison was a correctness comparison,
not an equal-durability speed target.

The diagnostic native block module built from the same three-file patch.
It refused a write while the userspace owner held authority, then
acknowledged FLUSH under its own grant. After a QEMU process cut, ublk
reopened and matched all 2,048 blocks. The mixed fixture injected a
selector write error after 840 acknowledgments; native block fenced the
failed write. Cold reopen preserved the ordinary filesystem, current
volume, retained clone and snapshot through native and ublk handback.
This verifies those guest histories, not electrical durability or an
integrated package of current `master`.

| Checked evidence | SHA-256 |
| --- | --- |
| Model run | `7c4a90c935b7de938eecd8647817acba81532ef88147cf5849191ba014536f2f` |
| Diagnostic VFS build | `ccdf8b577cd97cd5d6e9b0a23cbaf6d489c090ad832986fc8fc06d08de07b407` |
| Wire comparison | `05d9a54850a072c0c89c80809795d6b4fdc0f65e536ace20f4c99c05f04e47b1` |
| Mounted faults and interop | `1704868f241244703e260b4e1635b6d07c036dd8c83cbae8a8af159f840033a4` |
| Four workload pairs | `1c8d5fd446084c72d7caef7ae0d9c1daf60ec362a7403d33b406925a2b55549f` |
| Diagnostic block build | `02549a28de9e52de1ee0f6290de1ec0bb9ca971cef959724bfa7a264e5b2b8c4` |
| Native block FLUSH, fault and cold handback | `6fd7ca7e980eb9adc7d6d5226216560e18b8f03355f23a76ba7deaef9353de72` |

#### Native append chooses EOF across hard links

The exact installed `531c49c71` kernel carrier opened an `O_APPEND`
descriptor but returned `EOPNOTSUPP` on write. The two rejected calls
left the file positions, native and FUSE readback, and every member
byte unchanged. Ext4 accepted two concurrent 64 KiB records through
separate aliases, preserved both inode identities, and retained exact
bytes after an abrupt VM stop. Both an open-time flag and `F_SETFL`
were exercised. Each append kept its own record contiguous.

Keeping the same installed CLI and Linux `7.3.8` kernel, the rebuilt
VFS module matched those results. `pwrite` with inherited append and
`pwritev2(RWF_APPEND)` appended without moving the open description's
position. `RWF_NOAPPEND` wrote at the explicit offset. The file-size
limit admitted exactly four bytes of an eight-byte append and returned
`EFBIG` with no position change on the next call. The same bytes and
inode identities were present through both aliases in cold native VFS
and read-only FUSE. The baseline and candidate each ran 14 boots,
including ext4 controls.

For both flag schedules, an injected first-normal-selector write error
returned `EIO` without advancing the description. Reads through the
other alias and a separate inode and file sync were fenced. Cold
read-only native VFS left both old aliases and the full member intact.
Intact repair recovered exactly the staged append and preserved both
aliases in native VFS and read-only FUSE (12 boots). The checked-in
`--sync-growth-only` runner adds a hard-linked `O_SYNC|O_APPEND` arm:
`writev` returned only the accepted 128 KiB prefix across a chunk
boundary; failure left the non-EOF position intact; readmission and
cold handback preserved the exact bytes, identity, link count, and the
reported success timestamps. All 22 boots passed, including the old
single-link cases. The focused changed-package build and 250-theorem
namespace audit passed.

The full-root publication still requires a clean predecessor. The
separate selected-intent lane keeps its one-link admission rule.
Detached append, sparse or pending-intent predecessors, and writable
mappings are not covered. The prior same-kernel `generic/001` timing
(90.36 s vs ext4 3.46 s) remains a failed gate, not a timing for this
patch. The change fixes correctness and does not qualify performance.

| VM102 evidence | SHA-256 |
| --- | --- |
| Installed baseline (`native-append-offset-fixture.fOkE8q/baseline`) | `118ca3131826c99f64daa9ad04a74cad31e2bd93f8eb1de0da1e04d5156aad76` |
| Rebuilt module live and cold, same directory `/candidate` | `b0f71d515479edc357b1a8edc248a814c790da13822e25f7734ffb299483d2fc` |
| Selector failures (`native-append-offset-fault.oiIzcv/candidate`) | `b1745d07a18d1a158c7018d0f2c0eb407e4a17de73fd7d3454754ac423c1e3f2` |
| Sync-growth regression (`native-append-offset-linked-regression.7iSuty`) | `7e4986759f5f4bf48bb473288178360eaa5b3acf815f0ae5c53ee62a8ba836dc` |
| Rebuilt module stage (`native-append-offset-build.LqlB98`) | `8a1d30b729a3b0c52fed7ddefdbe2dde78d1bd580be97d23e92d8cf30c3b21f8` |

The ordinary inventory seed and ingest-marker fixtures require an unheld
full inventory before their existing cut checks. They do not use a delta
tip as evidence of a complete inventory. The separate `hosted-delta.py`
fixture covers the explicitly selected-delta cases.
