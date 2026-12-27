# Recreate the Linux 7.0 selftests archive slice

Start with the trusted, uncompressed upstream `linux-7.0.tar`. Use Python
3.11 or later and an existing private scratch directory outside the checkout.
The script verifies the input SHA-256, preserves the subtree's directory
modes, links and file bytes, and verifies the resulting archive and oracle
against the exact inputs used in the earlier mirror comparison:

```sh
bash validation/source-tree-slice/prepare.sh "$LINUX_TAR" "$SCRATCH"
```

The reported directory contains `selftests.tar` and `selftests.json`. Use the
same files on both backends with `scripts/tidefs-source-tree-check.py`.
The slice has 5,198 paths and 25,128,021 file bytes. Recreating it neither
runs the mounted comparison nor qualifies the full Linux source workload.

The [16,384-file archive prefix comparison](linux-7.0-prefix-16384-comparison.md) records a separate input, OpenZFS timings, and TideFS owner-cut and close-fault checks.

The [SSD-backed archive comparison](ssd-archive-comparison.md) uses a
separate TideFS source archive to compare default TideFS, two detached
allocation trials, and OpenZFS through the application sync boundary.

The [full Linux archive comparison](linux-7.0-full-owner-cut-comparison.md)
records exact verification after a forced owner and guest stop, and the
remaining default TideFS performance gap.

## Check more inode fields on the full Linux archive

The timed checker verifies names, types, permissions, regular-file sizes,
symlink targets, and file contents. For the trusted Linux source archive
extracted as root with `tar --no-same-owner`, use a separate inode check for
modification time, user and group IDs, and link count. The check expects
UID and GID 0 throughout. Each file and symlink has one link; a directory has
`2 +` its number of immediate subdirectories. The check does not compare the
mount root, which is not an archive entry. It refuses tar entries with hard
links, other owners, set-ID bits or non-integral timestamps.

Generate the oracle once, outside measurement, and keep it outside the test
filesystems. Do not substitute this check for extraction or the timed checks.
Run `before-sync` once after extraction and `reopen-1` and `reopen-2` on the
fresh mount, after each pass's timed `lstat` phase and before its byte phase.
Use the same order on both backends. The check exits 3 on a mismatch and
prints the first six examples.

```sh
stat_check=validation/source-tree-slice/verify-inode-stat.py
python3 "$stat_check" manifest "$archive" "$stat_oracle"
python3 "$stat_check" verify "$stat_oracle" "$mountpoint" --phase before-sync
# After the last file and directory sync and the fresh writable mount:
python3 "$stat_check" verify "$stat_oracle" "$mountpoint" --phase reopen-1
python3 "$stat_check" verify "$stat_oracle" "$mountpoint" --phase reopen-2
```

## Repeat the full archive owner and guest cut

Use a disposable x86-64 Ubuntu guest with nested KVM, Linux
`6.8.0-147-generic` and its matching OpenZFS modules and tools. Install
GNU tar 1.35 from the measured Ubuntu package, Python 3.12, BusyBox,
QEMU, cpio, gzip, zstd, binutils, and sfdisk. The runner stages only the
runtime into a networkless guest. It uses two vCPUs and 2 GiB of RAM in
both arms. Each write arm gets a fresh 12 GiB raw carrier with
`cache=none,aio=threads`. Use the same host and carrier storage for both
arms. Set aside more than 43 GiB of free scratch space for the full input.

1. Build the default `tidefsCtlRuntime` at the exact revision under test.
   Record the Git revision and the installed executable SHA-256.
2. Obtain the trusted uncompressed Linux 7.0 release tar. Use a private
   scratch directory outside the checkout. Pass the installed CLI and its
   digest explicitly:

   ```sh
   mkdir -m 700 "$scratch"
   python3 -IB validation/source-tree-slice/compare-archive-cut.py \
       "$archive" "$tidefsctl" "$scratch" --cli-sha256 "$cli_sha256"
   ```

3. Record the per-arm results and console logs. The runner derives both
   oracles, validates the CLI and input hashes, and measures extraction
   plus explicit file and directory syncs. Immediately after the last
   directory sync, it kills the verified TideFS owner via PIDFD. Both arms
   stop the guest at the serial marker and then boot a fresh guest on the
   same carrier. Each fresh writable mount runs two names/stat/byte
   passes including the untimed inode checks above. A successful arm
   removes its carrier. A failed write or verify retains its carrier
   and console for diagnosis.

The default extraction cutoff is 600 seconds. `--correctness-only`
allows 1500 seconds so a slow run can still expose integrity failures;
that option cannot establish the performance gate. `--probe-only`
checks both guest runtimes and oracles without mounting or timing an
archive. A successful runner exit establishes correctness for the
selected input, not parity with OpenZFS: compare the reported phase times
separately. The cut is not physical power loss and OpenZFS `sync=standard`
does not promise TideFS's ordinary-close failure behavior. The comparison
applies at the explicit file and directory sync boundary.

## Signed default mirror versus OpenZFS

On `tidefs/tidefs@9ea3b74184eefdb4915da382fa1f2bac448eba44`, TideFS took
18.69 times as long as OpenZFS to extract the fixed selftests slice and
explicitly sync it. All six runs verified 5,198 paths, 4,835 files, and
25,128,021 bytes twice after clean export and fresh import.

The three alternating pairs ran untraced on the same Linux
`6.8.0-147-generic` host, with two fresh preallocated 1 GiB loop members
per mirror. TideFS used the default buffered FUSE profile with `noatime`
and without `--writeback-cache`. The private `/run/tidefs` mount differed
from `/run`, so the owner logged `EXDEV` and disabled its own read-cache
retention in all six TideFS imports. The read timings apply to that setup.
OpenZFS `2.2.2-0ubuntu9.5` used standard sync with compression,
deduplication, and atime updates off. Both used the same `tar -xpf` checker,
then explicitly synced every file and each directory, including the root,
in postorder for directories. The reopened TideFS mount was read-only;
the OpenZFS workload only read from its normal import. The first-read phase
followed name and metadata checks, not a host cache purge.

| Mirror | Extract through explicit sync (s), in run order | Median (s) | Range / median |
| --- | ---: | ---: | ---: |
| TideFS | 28.183 / 28.056 / 30.379 | 28.183 | 8.25% |
| OpenZFS | 1.487 / 1.525 / 1.508 | 1.508 | 2.50% |

| Other median times | TideFS | OpenZFS |
| --- | ---: | ---: |
| Extract | 24.964 s | 0.872 s |
| Explicit sync | 3.251 s | 0.653 s |
| Clean export | 0.456 s | 0.116 s |
| Reopen to mount ready | 1.819 s | 0.189 s |
| First exact content read | 8.181 s | 1.832 s |
| Warm exact content read | 6.904 s | 0.756 s |

TideFS exceeded the 5% spread limit. This is a performance miss, not a
stable estimate of improvement over earlier runs on a different kernel.
The comparison matches application sync calls, not ordinary-close or
physical power-loss guarantees. It does not qualify the full source tree.
Two setup attempts did not time TideFS: one hit loop-device ownership before
create, and one stopped when a read-only OpenZFS import would not export.
The completed comparison settled udev, checked exclusive loop ownership
before each arm, and used normal OpenZFS import. It retried no create.

| Evidence | SHA-256 |
| --- | --- |
| Archive and exact metadata/byte oracle | `a27d3e81042d451d4f4a0544ce661bec0aa36a73f0869b11f88d02b1ea7c8f4b`, `f7f34cf9ae50d1fc823aab09fb6c6cb44fe83ede48ccd9d28af054c2388e4381` |
| Matched run | `9ed76e4bc18002966465f6d54c655c35cf4f293b11969fef9eaef3d4ba9c2477` |
| Loop ownership control | `afbbb55512a343e54f34bd867aee8da632cc6da9ed1e986bf826fbc9e7530dfc` |
| Read-only import control | `d08985c3eefa720e02ed1f61ae1085c3bd50cdfd267a1deff21737063df22a58` |
| Rocq check of matched input, export/reopen, and observation order | `bf00e5a45c29819027fe8badfdb279dfcdb1d1f3c93e68496f215a3361d48f34` |

## Repeat with mounted read retention

The same signed `tidefs/tidefs@9ea3b74184eefdb4915da382fa1f2bac448eba44`
recovered the fixed slice exactly in three more alternating pairs against
OpenZFS. TideFS still took 21.02 times as long through explicit sync.
Both mirrors used the same host, kernel, workload, member sizes, sync
calls, and mount options as the earlier comparison.

The repeat put `/run/tidefs/cache-ram` on the same private tmpfs as
`/run`. All six TideFS imports reported a reserved host slot and a
32 MiB owner read-cache limit. Each read-only owner started at zero and
retained 976,438 bytes after the two exact scans. Each reported 4,820
fills, 4,564 evictions, and zero data hits. This distinguishes enabled
retention from useful hits on this ordered scan. Both reads verified
5,198 paths, 4,835 files and 25,128,021 bytes. The first read followed
metadata checks; the harness did not purge the host cache.

| Mirror | Extract through explicit sync, by trial (s) | Median (s) | Range / median | First exact read median (s) | Warm exact read median (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| TideFS | 28.811 / 32.955 / 33.115 | 32.955 | 13.06% | 8.837 | 7.510 |
| OpenZFS | 1.409 / 1.568 / 1.645 | 1.568 | 15.07% | 1.965 | 0.772 |

Both spreads exceed 5%. The repeat rules out disabled owner retention as
an explanation for the large gap on this build. It does not isolate a
cache cost or qualify a newer cache implementation. A preliminary run
stopped before timing because `findmnt` listed both stacked `/run`
mounts. The corrected probe checks the filesystem of the resolved paths;
the owner reports admission separately. Rocq checked reservation and
anchor rules, not cache hits or timing.

| Evidence | SHA-256 |
| --- | --- |
| Six matched runs | `e38bcc44fda6a5eae171afd71978eaa0e4793fc97633983605c1eeecc8278be2` |
| Two smoke arms | `1b01fdf804c5d3841abe3169ec0d1837176725045d1faba2ef60282ba8767635` |
| Mounted cache policy model check | `33d19a6828fe2d71ddc4a1b55824816de8382a7be203b43e3613d11a3b7bfc5d` |

## Check recovery after losing the TideFS mount owner

Use a disposable local FUSE mount on a regular member file and a private
mountpoint that no other process will replace. Use the same archive and
oracle for extraction, sync, and verification. Keep both outside the
mount. This is a process-loss test, not a power-loss test.

Start `tidefsctl pool import POOL --foreground --mountpoint MOUNTPOINT
--devices MEMBER` in the background and keep its child PID. Once the mount is ready and the
archive is extracted, run the checker with that PID, executable, and member:

```sh
python3 scripts/tidefs-source-tree-check.py sync-cut "$oracle" "$mountpoint" \
  --owner-pid "$owner" --tidefsctl "$ctl" --member-file "$member"
```

The checker opens a Linux PIDFD, checks the mount namespace, command,
executable and held member, and sends `SIGKILL` only after every file and
then directory sync succeeds, including the mount root. Treat a nonzero
checker status, a missing `owner_cut: true` result, or an unexpected owner
exit as a failed test. Wait for the child to exit from `SIGKILL`, unmount
the dead FUSE mount, and rerun the foreground import against the same member.
Run `verify` once, with its default two exact passes. Use
ordinary `sync`, not `sync-cut`, for an OpenZFS clean-export reference.

## Attribute the cost of a small mirrored extraction

A synthetic 320-path archive reproduced the foreground gap on the same
Linux `7.0.0-44-generic` guest. This is not the selftests slice. It has
256 files (64 empty), 32 directories, 32 symlinks, and 3,071,392 file
bytes. Three alternating pairs used fresh preallocated 384 MiB member
files, two per mirror. TideFS used its default local FUSE path. OpenZFS
used standard sync, checksums on, and compression, deduplication, and
atime updates off. Both ran `tar -xpf`, explicitly synced each file
and directory, exported cleanly, and passed two exact reopen checks.

| Median of three untraced runs | TideFS | OpenZFS |
| --- | ---: | ---: |
| Extract | 1.368 s | 0.065 s |
| Extract through explicit sync | 1.638 s | 0.100 s |
| Clean export | 0.097 s | 0.039 s |

In two separate traced TideFS runs, every nonempty file close contained
one `fdatasync` on each member; empty file closes contained none. The
192 data closes took 1.71–1.75 s in each trace, of which 0.60–0.61 s
was inside those member barriers. The 32 symlink creates took another
1.06–1.07 s and contained 302 `fdatasync` and 148 `fsync` calls across
the two members in each run. File opens, writes, and metadata calls
also contributed. Tracing inflated extraction time; use these traces
to locate work, not to estimate untraced speedups.

The file close path showed no duplicate data barrier per member to
remove. Start with symlink creation: check whether the target and
creation attributes can share one publication, keeping inode number
reservation, ownership and ACL inheritance, the mirror acknowledgment
floor, and error reporting. Require exact recovery and fault checks
before claiming a gain. The application sync schedule was matched, not
the durability or error guarantees of ordinary close. These results do
not qualify either filesystem for equivalent failure recovery or the
full archive workload.

| Artifact | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `tidefs/tidefs@d3bf37251` |
| Synthetic archive | `2c6f1540ca22f701b5b627a7fca38962426f281d92b629cf7cd7da2975190985` |
| Timing and exact reopen log | `d51bcae7105ebd8fadd117ae0dbf620998451bce8a53d55d31afe0d24c827fcf` |
| Tar and member syscall traces | `1a223f7b69ff6036027418c72ae844646e241f11d6e6ac546440ba300e5ad365` |

## Check the mounted symlink publication boundary

The private pilot put the final POSIX mode, UID, and GID into the first
inode record on an auto-committing local mirror. Ordinary FUSE disables
auto-commit, so the trial used the existing path. Do not enable
auto-commit just to reach the new path: that would add a foreground
checkpoint where the mounted policy defers one.

On Linux `7.0.0-44-generic`, a non-root caller created links under a
setgid directory with a default ACL on fresh two-member, file-backed
mirrors. Three untraced pairs each created 24 links. The median of
the run medians was 9.34 ms on the baseline and 9.54 ms on the pilot.
In a separate eight-link trace per build, each member issued 35
`pwrite64`, 35 `fdatasync`, and 18 `fsync` calls during the link
requests on both builds. The pilot did not remove the observed cost.

Clean reopen verified exact link targets, inode numbers, caller UID,
inherited GID, and the same mode. Linux returned `EOPNOTSUPP` for reading
the link's access ACL, so this does not verify its stored ACL bytes.
An owner cut before directory sync recovered none of the 24 links on
either build; two cuts per build after syncing the parent and root
directories recovered all 24 exactly. These runs verified the existing
mounted path, not the pilot path or physical power-loss recovery.

The [content batch](#batch-the-target-and-manifest-on-a-local-mirror)
below targets these writes instead of forcing a namespace checkpoint.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline and private pilot sources | `tidefs/tidefs@fc2b756d5`, `tidefs/tidefs@370512d5b` |
| Timing and clean-reopen log | `9b7549b92cc27197e2226d9972280a3becc7c134a32625fec5413c7303ab058e` |
| Owner-cut log | `1d14302a415235dcdfeb432d5878906dd8f57d59c9ae0e5f10102be84a96bc77` |
| Writer and member syscall traces | `f4b64e9497c97df9962007f70fbb7eed3c5914f0abb0602515e180bccdabbce9` |

## Batch the target and manifest on a local mirror

Before a new short symlink enters the namespace, the complete local
mirror writes and verifies its target and manifest in one Pool batch.
The manifest uses the batch's exact target checksum and receipt
generation. The batch does not select a filesystem root. Empty and
multi-chunk targets, deduplication, quorum, and non-admitted pools keep
the existing path.

On Linux `7.0.0-44-generic`, a non-root caller created 24 links under a
setgid directory with a default ACL on fresh two-member file-backed
mirrors. Across three untraced pairs, the median of the run medians
fell from 9.12 ms to 2.74 ms. In a separate trace of eight creates,
each member went from 35 to 11 `pwrite64` calls, 35 to 11 `fdatasync`
calls, and 18 to 2 `fsync` calls. Clean reopen preserved targets,
inode numbers, modes, and ownership. Linux did not expose the links'
access ACLs for verification.

Neither build recovered unsynced links in the owner-cut trial. After
syncing the parent and root directories, both recovered all 24 links
exactly. Two injected member sync failures on the integrated candidate
returned `EIO`, left the failed link absent before and after reopen,
and preserved the previously synced link. Further creates were refused
until reopen. This is not a physical power-loss test or a matched
OpenZFS or Ceph comparison.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Matched source pair | `tidefs/tidefs@88b5585ab`, `tidefs/tidefs@5238aa8c3` |
| Matched timing and owner-cut log | `87a864d0070fc0ac6d96425f6a240f1bd0eed5b69bb1d8640eaff5ddf05` |
| Matched writer and member syscall traces | `057018e101e26d8ba27ac4121bf5ec7fb218b49fb371f8f9c786e514281d86b3` |
| Integrated candidate retest and fault log | `5514f2548a24a604730d8e127b9eadedcc9670064e0142eea3dd72d6c6a1bfee` |

## Rerun the small archive after symlink batching

The batch cut extraction through explicit sync by 11% on the same
320-path archive. We ran three interleaved trials per build and reference
on fresh two-member file-backed mirrors. The TideFS builds differ
only by the symlink content batch. OpenZFS uses `sync=standard`.

| Median | TideFS before | TideFS with batch | OpenZFS |
| --- | ---: | ---: | ---: |
| Extraction | 1.417 s | 1.217 s | 0.064 s |
| Extraction through explicit sync | 1.667 s | 1.477 s | 0.100 s |

Each run synced 256 files and 33 directories and verified all names,
attributes covered by the oracle, file bytes, and link targets twice
after clean read-only reopen. The application sync schedule matches;
ordinary-close durability and error guarantees do not. This does not
qualify the full source-tree workload or physical power-loss recovery.

Separate traces still found one data barrier on each member in 191 of
192 nonempty closes for each build. One member call fell outside the
attribution window in each trace. Outside file close, member data syncs
fell from 303 to 111 and full syncs from 148 to 20 across both members.
The next target is time spent in regular-file write and close, not
removing a duplicate close barrier the traces do not show.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Matched TideFS sources | `tidefs/tidefs@119d340e1`, `tidefs/tidefs@b76b61511` |
| Timing and exact reopen log | `17843854c9bb956ad55db5b8bc6249b3f0bddda8dd36c0d03f4ecb177b195ffa` |
| Tar and member syscall traces | `b9445e86efef59114b8b1593ddcba1317f26ebbe0341a17ca7127a37830f4a77` |

## Check empty predecessor retirement on mirrors

The private prototype extended the singleton retirement shortcut to a
complete local mirror. It kept the strict predecessor read and skipped
retirement only when both members had no live payload or receipt slot.
It did not change close error handling, member barriers, or root
publication.

In three interleaved pairs on Linux `7.0.0-44-generic`, median extraction
was 1.168 s on both builds. Through explicit file and directory sync,
the medians were 1.436 s on the baseline and 1.412 s on the prototype.
Both builds verified the same 320 paths and bytes twice after clean
read-only reopen. The small sync difference does not establish a
close-path gain. In one trace per build, all 192 nonempty closes still
contained one write and one data sync per member; call counts were also
unchanged outside close. Keep the prototype private. These runs verified
clean reopen, not either build's error or crash path.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Matched baseline and private prototype | `tidefs/tidefs@29aa56731`, `tidefs/tidefs@c098e15eb` |
| Timing and exact reopen log | `6541033fcf84e45c05342b4b3920bea37f7f37df4dfd6964fa2d4979f8c418da` |
| Tar and member syscall traces | `10fb36936f1ec3490718eb74530743f38feccc0c5c4d2bdb4ffc0ba57bead380` |

## Measure close phases without syscall tracing

Member sync, not encoding or lock acquisition, dominated regular-file
close dispatch on the serial 320-path archive. We ran three interleaved
trials per configuration on the same Linux guest and fresh file-backed
mirrors. Median extraction was 1.167 s for the stock build, 1.167 s for
the instrumented build with the probe disabled, and 1.217 s with the
probe enabled. The enabled probe adds
measurement and logging overhead; use it for attribution, not speedup
estimates. Each run synced the same files and directories and verified
the exact archive twice after clean read-only reopen.

| In-process phase | Sum per run, across 192 nonempty closes |
| --- | ---: |
| FUSE close dispatch | 669–685 ms |
| Member sync, both members | 543–568 ms |
| Pool append planning and writes | 58–64 ms |
| Load and verify Pool readback | 28–30 ms |
| Placement preflight | 7.3–8.0 ms |
| Guarded chunk preparation | 2.8–3.1 ms |
| Initial engine and owner lock acquisition | 0.24–0.27 ms |

Member sync includes the member's sync helper, not just the syscall.
The probe starts inside FUSE dispatch, so it does not measure kernel
queueing before dispatch or establish how concurrent closes behave.
The earlier `strace` intervals therefore do not justify optimizing
pre-barrier preparation or adding workers to this serial workload.
Any lower-latency path must still return member errors to the close
that waits for them and preserve the explicit-sync recovery floor.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Stock and private timing sources | `tidefs/tidefs@705050cf3`, `tidefs/tidefs@8fe336f96` |
| Interleaved timing and reopen log | `e9b6059212700cdd4655a1982923db0128dca4616520701b089c6cf1e990041e` |
| In-process phase samples | `0e0685aa9bde00796b26c73c533fbddab08e8b7c0f4bed2b556ec206d8c1f51e` |

## Buffered tar extraction with a RAM-backed member

A stock `tar` extraction on an ordinary buffered FUSE mount still put nearly
all owner CPU time on one thread when the backing member was a sparse tmpfs
file. This was a separate 2,994-path TideFS source fixture, not the Linux
selftests slice or a physical-media performance comparison. The qualified
hosted READ/WRITE options were unset. After each of four runs, clean export
and read-only import verified all paths and metadata and 63,987,953 bytes in
2,483 files.

| Observation | Result |
| --- | ---: |
| Untraced tar extraction | 5.478 s |
| Untraced subsequent file and directory sync | 1.297 s |
| Untraced FUSE dispatcher CPU during extraction | 3.625 of 3.687 owner CPU seconds |
| Trace: 13,670 FUSE `WRITE` replies | 1.382 s total dispatch-to-reply time |
| Trace: 2,483 FUSE `FLUSH` replies | 1.238 s total dispatch-to-reply time |
| Trace: successful member syncs within the `FLUSH` intervals | 2,495 calls, 4.1 ms total on tmpfs |

The request trace joined all callers during tar's request window. Filtering
by tar's PID alone misses operations whose kernel requests have no matching
caller PID. Time from request receipt to reply is neither CPU time nor kernel
queueing time. In a separate sampling run, two BLAKE3 symbols accounted for
about 21% of 225 userspace CPU samples. That sample does not identify which
hashes can be removed or moved, and it does not rank the causes of the current
operator run.

The RAM-backed result isolates a serial software cost; the existing mirror
measurements also show a substantial cost from member barriers on disk. Keep
both effects in the acceptance workload. Pair a change to ordinary `WRITE`
and close with an unchanged build and OpenZFS on equivalent disk, using the
fixed Linux selftests slice above. Measure tar separately from explicit sync,
verify exact contents on reopen, and check close errors and the explicit-sync
recovery boundary. Do not substitute aligned single-leaf `fsync` throughput
for this test.

| Item | Revision or SHA-256 |
| --- | --- |
| Linux CLI source; hosted options unset | `37d9fcb6ef9c2c933398107be53954362d5c8c1c` |
| CLI | `3c0b4e1a979731589c7a9ee5e1cac517ecd0b79b6164c7da7290784820db5f2a` |
| Uncompressed archive | `27b85eae962e79052812e5203a0b781f49d8e2855882455170b074d422ef26dd` |
| Oracle | `13d145f6258d5aa036fbfd83f12630f5aa037ca8d5c9581a489101f231cd1375` |
| Timing and CPU sample | `8480e38fc6ba9eb884e6da4522a116b28bfcfe6d33a840ba0a12d1f50f47da1c` |
| Syscall summary | `5ad3f97b69db2369ca71e55d3cea4dee4236ed04f4879bf674728a928e14df23` |
| FUSE request and member-call join | `d5458dd34ae2ccab1c9443840717f6ad7dd7a18def6f48fe6c3d25ec4e32848c` |

A small compile-time root-key trial preserved the key bytes. In six
alternating runs after explicit sync, each build reopened the other's
file-backed Pool and verified the same archive. Median extract was 5.478 s
on the unchanged build and 5.579 s on the trial; there is no extraction
gain to ship. Keep the trial off `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Root-key trial | `tidefs/tidefs@c367aa576` |
| Matched cross-build reopen log | `68f576acc9cdbc016ae82b949a4bc4145fcbee288fb9e8af6ddcbb802c587320` |


## Stock tar with a wider detached arena

The 4,096-slot trial fit the complete 2,994-path TideFS source fixture.
The first hosted run extracted the archive, then returned `EBUSY` on close
in the explicit file-sync sweep. The corrected trial falls back to
ordinary close if a speculative owner lookup is busy before a transfer
starts. It does not retry an error from a submitted transfer.

With the correction, both hosted runs and both controls passed explicit
file and directory sync and recovered all 2,483 files and 63,987,953 bytes
after killing the owner. Stock and inline detached extraction took 5.581
and 5.681 s. Hosted extraction took 7.152 and 6.533 s. The hosted owner
also used more CPU in both runs: 4.595 and 4.388 s versus 3.794 s on stock
and 3.850 s inline. These diagnostic runs used one tmpfs-backed member.
They qualify archive recovery under this process cut, not throughput or
physical disk parity with OpenZFS.

| Item | Revision or SHA-256 |
| --- | --- |
| Experiment report | `tidefs/tidefs@2b79b7743` |
| Original refusal log | `4d48c7489fe31f209223ce6113067910fe2ab6c1da3c467fcbab5951a403d36b` |
| Build and four archive runs | `411ef669670598e80f2cdb8b71312459c7c671ba55098cee943f1a5e9f22be5b` |

The parent-edge experiment reused a checked live receipt and child birth
when an unrelated commit or snapshot did not change the file. Replacing
the live file required one strict parent read; the old snapshot still
returned its own bytes. All four archive runs reopened with the same
payload digest after sync and owner loss. Hosted extraction still took
6.585 and 6.330 s versus 5.631 s on stock TideFS. The change avoids reads
but still visits the tracked edge set and writes a flat directory.

| Item | Revision or SHA-256 |
| --- | --- |
| Exact parent-edge trial | `tidefs/tidefs@fad79d378` |
| Linux build, archive, mounted and Rust tests | `555f3d59b99238ff1f9122abfa14b4f6391fd26482ea9c8578984dc7c9a16886` |

The paged allocation trial wrote only one of nine occupied groups when
releasing a snapshot. A process cut before selection kept slot 256
protected; a cut after selection allowed reuse at a new birth. Damage
to a selected group refused import. All four archive runs reopened with
the exact tree after sync and owner loss. Hosted extraction took 6.633 s
in both runs, versus 5.530 s on stock TideFS and 5.681 s inline. The trial
limits page writes; it still scans the tracked rows for changes.

| Item | Revision or SHA-256 |
| --- | --- |
| Paged directory trial | `tidefs/tidefs@5a7d61db1` |
| Linux build, cuts, corruption, mounted controls and archive runs | `b4b331140bb13a25d57414c12b1181aeb70be0e522a4706ead4aba0b545c7895` |

The live allocation delta trial visited no allocation rows for an
unrelated commit with 34 live allocations. Removal and subsequent
reuse each visited one row. The Pool still compares the authenticated
manifests and walks the directory index. Import and snapshot changes
still take the full projection path.

All four archive runs recovered the exact tree after sync and owner
loss. Hosted extraction took 6.736 and 7.138 s, versus 7.390 s on stock
TideFS and 7.844 s inline. Each control ran once, and both were slower
than in the previous trial. The visit counts establish the work saved;
the timings do not establish an extraction speedup.

| Item | Revision or SHA-256 |
| --- | --- |
| Live allocation delta trial | `tidefs/tidefs@5df1f6bd7` |
| Linux build, mounted recovery, archive and focused Rust tests | `0215751f9bbbc70d8c210cc01c9ecb9357638f2f591487cd9dac9215dd28a883` |

## Foreground workers and raw file creation

**The 128-file prefix still misses the speed target.** The first change
let unrelated requests finish but did not show a serial speedup.
Holding new names and timestamps for one funded root reduced the number
of selections. File data still had to reach the member before close.
The [fault controls](../mounted-close-member-write-failure/README.md#a-new-name-and-its-times-share-a-paid-root)
exercise that distinction. None of these runs qualifies a full unpack.

Run the [owner and guest cut](#repeat-the-full-archive-owner-and-guest-cut)
with the pinned 870,400-byte Linux 7.0 input. Each comparison used three
rounds of OpenZFS, the earlier build, OpenZFS, the later build. OpenZFS
2.2.2 used `sync=standard`, atime and compression off, with cache flushes
enabled. All 36 fresh imports matched names, attributes and bytes twice.
That covers guest loss, not physical power loss.

| Installed CLI | SHA-256 |
| --- | --- |
| `8932c1e37b` stock | `093f062fa2b1b42df23609f88beea6761cf06664156b0d4dadc9c29caeb7a064` |
| `095e09ad19` posted checkpoints | `3e2438e86209a6211b77d47f1ed5d5c7f6867e044353f89e14ed10013e309ca2` |
| `377f7b9d36` grouped names | `801e86281b7f02aadf475ce9124c4e800330fdaa012a5364663d0d9249b87c72` |
| `6d8bfed7ca` adjacent read | `ddd237576bb00ad51a29f4741e8ffb4a8c75cdd7e37183bb0194b4be05d9a22b` |

Through sync sums extraction and explicit syncs. It excludes boot, the
attribute check before sync and reopening. The last two columns sum the
separate timed name, stat and byte checks after import. They exclude the
additional attribute oracle. Each TideFS row gives the median of three runs. Each
OpenZFS row uses all six in that comparison. Disk flushes count only
extraction, not the subsequent drain.

| Comparison | Build | Extract (s) | Through sync (s) | Flushes | First check (s) | Repeat (s) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | stock | 26.137 | 26.343 | 679 | 0.348 | 0.310 |
| 1 | posted checkpoints | 26.325 | 26.522 | 687 | 0.541 | 0.303 |
| 1 | OpenZFS | 0.074 | 0.436 | 3 | 0.826 | 0.067 |
| 2 | stock | 26.297 | 26.476 | 680 | 0.370 | 0.296 |
| 2 | grouped names | 7.754 | 7.868 | 205 | 0.576 | 0.301 |
| 2 | OpenZFS | 0.068 | 0.559 | 2 | 0.900 | 0.070 |
| 3 | grouped names | 7.510 | 7.635 | 204 | 0.553 | 0.297 |
| 3 | adjacent read | 8.815 | 8.984 | 210 | 0.474 | 0.344 |
| 3 | OpenZFS | 0.092 | 0.481 | 2 | 0.671 | 0.066 |

Elapsed time through sync varied by more than 5%. In comparison 2 the
outer guest lost 29–35% of CPU time to steal during TideFS write runs. Even the
fastest grouped run through sync (7.75 s) took about ten times as
long as the slowest OpenZFS run (0.78 s). The grouped build wrote less
to the virtual disk during extraction (2,956 vs 13,676 KiB at the
median), but its first content check got slower. Neither a component
count nor a noisy median proves non-regression.

Separate tracefs runs paired syscall entry and exit by thread. These
numbers describe where callers waited. Do not add a nested worker wait
to the time already charged to its caller.

* Posted checkpoints: 649 of 685 `fsync` and `fdatasync` calls ran on
  `tidefs-Barrier`. Of those, 254 fell inside tar's `openat` calls and
  395 inside `utimensat`. The caller spent 10.57 s opening files, 14.69 s
  setting times and 0.36 s closing them.
* Grouped names: 128 timestamp updates followed a write and preceded a
  close. Of those, 117 each contained just one worker sync. Those syncs
  alone took 2.19 s. The gaps between application calls for those files
  totaled 1.22 ms. The corresponding OpenZFS run took 0.53 s through
  sync. Do not count moving this wait to close as eliminating it.
* Grouped names after import: all 128 nonempty first reads used two
  sequential member transfers each. Between submission and collection
  the owner spent 163 of the 305 ms inside the reads. The repeat used
  128 windows and no new member transfers. Stock spent 123 ms in first
  reads and 38 ms in repeat reads in a separate trace.
* With the adjacent read, 127 first reads used one member transfer and
  one used two. Submission through collection totaled 79 of 185 ms.
  The 128 repeat reads again needed no new member transfer. In comparison
  3 (untraced), first byte checks alone fell from 473 to 381 ms at the
  median, but repeat checks rose from 221 to 246 ms. OpenZFS needed 610
  and 28 ms respectively. The trace explains a change in work, not an
  overall performance win.
