# Local missing-mirror rebuild across an owner cut

Run in disposable Linux with `/dev/fuse`, mount/unmount permissions, `cc`,
`findmnt`, `fusermount3`, and an installed dynamically linked `tidefsctl`.
The runner creates all members under a new private scratch directory. It does
not accept an existing Pool, member path, or process ID.

```sh
python3 validation/missing-mirror-rebuild/run.py "$cli" "$scratch" blank
python3 validation/missing-mirror-rebuild/run.py "$cli" "$scratch" prefix
```

`blank` stops the owner immediately before its first positioned write to the
candidate and checks that the candidate is still blank. `prefix` stops it
after the fixture's 16th successful candidate `fsync`, during placement receipt
rebuild and before topology publication. The runner observes the stop, kills
the stopped owner, and checks that the command did not acknowledge completion.
The interposer affects only the first recovery owner. It adds no product
failpoint and does not intercept the retry. This is process loss, not a Linux
kernel reset or hardware power cut.

Both rows require exact reads on the fresh recovery-only mount **before**
retry, pending lifecycle evidence for the same candidate, refusal of a
different blank replacement without mutation, and a successful retry using
the same GUID. A normal writable mount must verify the live bytes, extract
exact retained snapshot bytes, pass scrub, and preserve a new write on reopen.
The harness leaves sparse members and logs in the scratch directory.

## Foreground reads during rebuild

Use disposable Linux and a new private scratch directory as above. Give
`foreground.py` a fresh result directory for each run. It creates fresh
128 MiB regular-file members; `--hold` also needs a C compiler and a
CLI that dynamically links `fsync`.

```sh
python3 validation/missing-mirror-rebuild/foreground.py "$cli" "$scratch" "$paced_log"
python3 validation/missing-mirror-rebuild/foreground.py "$cli" "$scratch" "$hold_log" --hold --require-progress
```

The paced probe alternates three idle and three loaded rebuilds and checks
every returned 16 KiB read against seeded bytes. It records intended
2 ms arrivals, syscall entry and return without hiding time spent waiting on
an earlier read. There is one outstanding read; the offered schedule is not
an independently saturated queue. Both arms warm 8 MiB of live data and
retain a different 8 MiB snapshot, a nominal payload of 12.5% of each
member's size before storage overhead. The probe checks write refusal in
recovery and times from rebuild invocation to a file and directory `fsync`
on a fresh writable successor. It then verifies scrub, live and retained
bytes and the new write after cold reopen.

The hold probe pauses only the calling thread after the candidate's 16th
successful `fsync`. It does not stop the owner, FUSE threads or survivor
I/O. A pre-opened foreground read enters during the hold. `--require-progress`
rejects a run with no exact read returned before release, even if all later
recovery checks pass. The 250 ms hold is a diagnostic window, not an SLO.

Use `--hold-scan --require-progress` instead of `--hold` to pause the
full blank-file inspection before the rebuild makes any media changes.
This arm also opens the mounted file during the hold and checks bytes.
Repeat with `--swap-candidate` and a fresh log directory: it substitutes
an equally sized blank file, requires refusal before lifecycle selection,
and checks the complete survivor, original candidate and substitute images.

At the same unoptimized build profile on VM102, the unchanged `f3601c48c`
completed zero reads during a 252 ms blank-scan hold. The change completed
125 exact reads in that window. Both owner cuts and the swap refusal passed.
With no artificial hold, the longest read in each of three loaded rebuilds
fell from 1.518–1.530 s to 0.961–0.968 s. Time to a durable write after
writable reimport remained 1.847–1.853 s across both builds. These
measurements isolate blank-scan contention; they do not establish progress
while candidate sync or root publication is held.

For the private candidate path, `--hold --require-progress` requires an
exact fresh open and checked reads while the candidate payload barrier is
held. Add `--private-copy-refusal swap` to replace the candidate's name,
or `--private-copy-refusal sync-error` to return `EIO` after the selected
sync. Each refuses before any successor receipt, checks the survivor and
candidate images, and resumes on a fresh owner with the same candidate
GUID. The cold writable successor must recover the live file, the retained
snapshot and the first synced update. The sync-error row is not a power cut.

On VM102, the unchanged `3cfef02d9` development build completed zero reads
in the held window. The change completed 125 exact reads in 252 ms. The
longest loaded read in three no-hold repeats fell from 0.961–0.974 s to
0.720–0.738 s; time to a durable write rose from 1.797–1.849 s to
1.897–1.898 s in that batch. The three raw loop rebuild overlap and resume
rows, the two owner cuts, and the two private-copy refusals passed. The
held progress and fault rows were repeated after the merge onto `d55eb404d`.
The development evidence manifest `frontier-integrated.checks.sha256` in
`rebuild-development.T0RES6` has SHA-256
`88ad293e8f64e0994ecea2d90dde19c1cb75912240a0a62bb076e28a181b7b2a`.
These are not packaged performance results. Receipt publication and root
reconciliation still stall reads; the held payload row does not qualify
those phases or the near-full gate.

For the remaining owner stalls, run the three phase-specific holds separately
using a fresh log directory each time:

```sh
python3 -I validation/missing-mirror-rebuild/foreground.py \
  "$CLI" "$SCRATCH" "$LOG" --direct-reads --require-progress --hold-authority receipts
# Repeat with live-root and fallback-root.
```

This diagnostic needs GNU `nm` and an unstripped Linux development build.
The shim holds only a survivor `fsync` whose stack runs through the named
publication phase; it does not guess from a global sync count. The direct
profile uses aligned `O_DIRECT` reads to bypass FUSE page and payload caches,
not the backing device's cache. One reader uses a pre-opened handle. A
separate reader opens a hard link not previously looked up on the degraded
mount and verifies the returned bytes. Both must finish a checked read
before release. The hold rows seed the extra link; the paced and near-full
fixtures do not. Live and retained bytes are still checked after reimport
even if the progress assertion fails.

At `15c0d71e3`, neither ordinary nor direct reads finished during any of the
three 252 ms holds. Direct reads finished correctly after release, and the
payload-sync control still completed 125 verified direct reads in its held
window. A separate stack trace of the unheld rebuild attributed a 775 ms
read wait to the serialized turn covering receipt publication, live and
snapshot reconciliation, fallback rotation and final evidence. The trace
adds overhead and is not a performance result. See
`rebuild-development.T0RES6/rebuild-authority-direct.checks.sha256`,
SHA-256 `e351d92546bd7121c691d84de34d3b1d47110791da1c36e147d82e1324eba718`.

The independent-reader fixture reproduced zero completions for both
readers in all three publication holds on the unstripped development
build whose code matches `86a8e9fb4`. Both readers completed in the
blank-scan and payload controls. The candidate swap and sync-error
controls also passed. Evidence: `rebuild-parallel-readers-fixture/checks.sha256`,
SHA-256 `fa48127ba36cf9286e2ef199a045dba3839703b5f208d82eda78f565841fac95`.

### Receipt publication prototype

On VM102, an unstripped development build of `f54b9e057` plus a private
patch completed 125 pre-opened direct reads and the fresh checked open and
read during the survivor's receipt `fsync`. The unchanged payload control
also completed 125 and the fresh read. Both live-root and fallback-root
holds still completed neither reader. The blank scan and candidate swap
and sync-error controls passed. Reimport verified the live file, retained
snapshot and the first new file and directory `fsync`.

During diagnosis, delaying only the fresh handle's close let the older
prototype complete 125 pre-opened reads. FUSE close performs read-only
`FLUSH` and releases advisory locks before replying. Both previously
entered the busy owner; the prototype validates the same handle under the
admitted read view and uses the same mount-scoped lock tracker. The final
run did not delay close or change the reader fixture. The predecessor is
admitted only through ordinary receipt appends and withdrawn before the
canonical selection; it does not serve through ambiguous selections.
The root hold stacks put live-root in a content-manifest receipt barrier
and fallback-root in the dependency barrier before canonical publication.
Any extension needs a verified predecessor or successor at each of those
barriers, with admission closed before any unverified selector.

The same executable passed two 17,792 KiB regular-file refusals, both
missing positions at nine raw-loop capacities, and two intact raw-loop
controls. Refusals retained exact live and cold reads and the pending
binding. Larger success rows persisted the first new write. The blank
and receipt-prefix owner cuts both passed with the original candidate,
retained snapshot and writable successor. These are process cuts and
development results, not packaged, kernel-reset or physical-power evidence.
The raw-loop rows qualify capacity and recovery, not concurrent receipt
reads on raw devices. The advisory-lock test run reported 27 passes; a
broader `lock_` filter also matched five unrelated tests that failed
identically on the unchanged `95863ca2` base.

| VM102 evidence, exact development executable | SHA-256 |
| --- | --- |
| `predecessor-fs-build5/build.sha256` | `9925337989240ba4200654c9970c4b4f712ef46e0d7a1090c318a3f8cb5ffd34` |
| `predecessor-fs-holds5/checks.sha256` | `eb5f2f5f705e24883afbdd0c34f373516999ef00632b31aa530cfc6e5879d385` |
| `predecessor-fs-floor5/checks.sha256` | `048043b0da3d13e55bbd5bc244991e4b1712099a8a27c0e156466233e1e92710` |
| `predecessor-fs-cuts5/checks.sha256` | `1352fb77b7fb2ae89f00e5f4ace14583df04949e9afc508aaae075cc0d161549` |

### Capacity and first writable import

Run `foreground.py` with `--near-full --direct-reads` to exercise read
continuity through tight capacity. The 17,792 KiB members keep an 8 MiB live
file and a distinct 8 MiB retained snapshot. At 77,824 mounted bytes
available, the CLI refused with `ENOSPC` after verifying every rebuild
receipt but before committing topology. In both `c1ec42301` and
`15c0d71e3` development builds the same mount then returned `EIO`; after
export, a fresh survivor mount recovered the exact live and retained files
and the pending replacement GUID. The test rejects that live `EIO` even
when cold recovery passes. A capacity refusal may pass only if reads stay
exact and the no-commit and cold-recovery checks pass.

The joined-roster check passes the same small-media row: the CLI still
refuses topology commit for lack of space, but direct reads and a fresh
read on the current FUSE mount stay exact. A cold survivor verifies the
same pending GUID and retained bytes. The two existing owner crash cuts
also pass. See `rebuild-near-full-tip.checks.sha256`, SHA-256
`6c2d207828bd6b18a251768e5637ea7404e6e1aa284dc1898b67f4a1bb16604f`.

In the same geometric sweep, 17,920 KiB allowed the topology to commit
but not the first new file write; 18,048 KiB completed the rebuild and
verified that write through a cold import. These are fixture thresholds,
not minimum supported capacities. `rebuild-headroom.checks.sha256` under
`rebuild-development.T0RES6` has SHA-256
`b9453ca6c52ec250a4ed64f7678c7e2b8f91af9c9228ec3c3a5920c3cfdd5a59`.

To rerun the boundary, use disposable Linux with `/dev/loop-control`,
`losetup`, `blockdev` and `udevadm`. If the runner isolates `/run`, keep the
udev runtime visible so it can settle the new loops before Pool creation.
The script creates and detaches its own loop devices; it takes no device
paths. Use an empty, private scratch location and a new log directory for
each row. For example:

```sh
probe=validation/missing-mirror-rebuild/foreground.py
python3 "$probe" "$cli" "$scratch" "$intact_log" --near-full --direct-reads \
    --loop-members --member-kib 17920 --capacity-expect intact
python3 "$probe" "$cli" "$scratch" "$edge_log" --near-full --direct-reads \
    --loop-members --member-kib 17920
python3 "$probe" "$cli" "$scratch" "$larger_log" --near-full --direct-reads \
    --loop-members --member-kib 18048 --capacity-expect success
```

The edge row accepts either a clean refusal or a genuinely writable
successor, and rejects `ENOSPC` on the first new write after a reported
success. Use `--capacity-expect refusal` with 17,792 KiB to keep the
known-refusal control and verify that the current mount still refuses
writes. The package run of these checks (and the regular-file refusal
control) is indexed by `loop-capacity-fixture/checks.sha256`, SHA-256
`dc19ee88e2e142a465839f4a4ae6c0caa477a0de31cabfc77521b74fbb908fe4`.

The same boundary reproduced on actual loop block devices with the
[offline-installed `8c4cf41fb` package](../offline-transfer/README.md#offline-verified-8c4cf41fb).
Each run used fresh raw loop members. The 17,664 and 17,792 KiB runs
refused before topology commit, kept the current FUSE mount readable and
read-only, and recovered the live bytes, retained snapshot and pending
replacement GUID from the survivor. At 17,920 KiB the rebuild committed
and writable reimport succeeded, but the first new 8 KiB write returned
`ENOSPC` during `write`, before `fsync`. After terminating that writer, a
cold read-only import still recovered both acknowledged versions. At
18,048 KiB and in each larger tested layout, the same write and both
`fsync`s succeeded and cold import read all three versions exactly.

The matched control used the same package and payloads but no rebuild.
The 8 KiB write and exact cold readback passed at 17,792, 17,920 and
18,048 KiB, and the write returned `ENOSPC` at 17,664 KiB. So a full
pool alone does not explain the regression at 17,920 KiB. No observed
failure lost acknowledged data. These are fixture geometries, not a
portable minimum capacity. The sweep and control manifests are
`loop-capacity/checks.sha256` and `loop-capacity-control/checks.sha256`
in the `8c4cf41fb` package evidence. Their SHA-256 digests are
`5eb1fc09c57ad61ff1bd5b542f5a3535719b5e867206a52c04be78faf3f32c9e`
and `05745e8160fe001c2026975825550cb255a33753cbcd4ea89ac62e5e5aa6ba20`.

A development trace at 17,920 KiB measured 68,920 bytes of raw Data
credit after rebuilding receipts, 24,586 after reconciling the live root,
and none after rotating the fallback ring. The first file write needed
11,281 bytes of append credit. The guard checks that credit after root
reconciliation and refuses before the first successor label if it is
zero. It leaves already-selected topology recovery alone. With the guard,
17,792 and 17,920 KiB refused without losing exact live or cold reads, and
18,048 KiB still completed rebuild and the durable write. Both owner cuts,
eight focused Pool tests, and `coqc`/`coqchk` for `MissingRebuildStoreScope.v`
passed. These are development results on base `6a18625b0` plus the guard,
not an offline package rerun. The trace and guard manifests are
`loop-capacity-cost/checks.sha256` (`4b376e94457c2803b4fa4f4e7fcc2bbc8009d391b587e64a6d097d401b3bcd84`)
and `loop-capacity-zero-credit-integrated/integration.sha256`
(`c9cfc3990e0531e469664aa3ba76b454b52624c1d4840138c9b2ba94c62d9394`).

On `220dd99e4` installed offline on VM102, all six unmodified rebuilds
completed in 0.810–0.819 s; the first successful durable write took
1.020–1.024 s from rebuild invocation. In each loaded run, a single
`pread` was blocked for 0.784–0.790 s. In the separate 252 ms thread hold,
no read finished during the hold; the read completed correctly after
941 ms, and the successor still passed all exact checks. The progress
gate rejected the baseline as intended. This is a read availability defect,
not a demonstrated durability failure. The members were files on a loop
ext4 filesystem backed by tmpfs on Linux `7.0.0-44-generic`. These small
warm tests establish neither a tail distribution nor parity with a
reference system.

The manifest for `m7-b851-integrated-offline.uTP3bj/rebuild-load-acceptance`
is `35cf4ae5373bc15729aa73cba2426e6ea690de1a8303cb8a7d6a8d7ebd5962b5`.

## Root preparation and fallback selector cuts

On clean base `76b782b43f296428eb08580a185a64ed9a97ad4b` plus unpublished
patch `fbae23fb6fe8327d77d34265306d54ad17a8b615caf1df80c3d1cd33449f4d53`,
the unchanged receipt, payload, live-root, and fallback-root holds each
completed 125 checked direct reads on an existing handle and a fresh
lookup, open, and read while the survivor barrier was held. Candidate
scan, pathname substitution and copy sync-error rows also passed. All
22 near-full rows and the blank-candidate and receipt-prefix owner cuts
passed. This is a guest development build, not a package or power-loss
result. The cutover model checked with `coqc` and `coqchk`; it assumes
verified selection and does not prove that the implementation resumes.

Two additional owner cuts used the fallback-root publication stack and
raw receipt-selector offsets to stop the actual owner before its first
selector write and after the first successful normal-selector
`fdatasync`. After `SIGKILL`, both cold recovery-only mounts read the
exact acknowledged live bytes, reported the pending replacement GUID,
and refused a different blank candidate without modifying the members.
Retrying the same candidate then failed: the before-write cut verified
only 56 of 57 receipts, and the after-barrier cut refused heterogeneous
placement receipt versions. Both failures also reproduced on clean
`76b782b43`, without the prototype. The selector cuts have not qualified
recovery or yet tested read exclusion while selection is held.

| Guest artifact | SHA-256 |
| --- | --- |
| Development build manifest | `6def62b8b875388dedcc9dda7042b2cd4d79f03fff1f3b73fcfc80846d8c0ba4` |
| Foreground holds and refusal controls | `c5f30c81e0fa6e0e64164485f506e5ffb71e22a0e21bef77d866a389e8d64289` |
| Near-full sweep | `2ed7d8e2206dd39905f3c0f6e537b7f5901fd3eed5b10061f76ff9bf08040cc4` |
| Blank-candidate and receipt-prefix owner cuts | `be3e8e08f4f4ed18dc981f21e3a4dd05d706bd92448db26a681bbedba3159704` |
| Prototype before-write cut fixture log | `3ffeeb6b6ff6b18b229fe0b7e7d7176d37d9cd79e97d145c7d38526b2e701a65` |
| Prototype after-barrier cut fixture log | `20cd017e5a63bba6b86d42fc8e3542b46299d3951cd2401dfa8a6530d592de34` |
| Clean-baseline selector-cut checks | `05d75e4f4559e841701cf75312fe152affff5a73b31cd3713c03a3e6b8c17bae` |

### Cold retry and selector exclusion after the fix

Build `5bed01e7577947cc4dd7619e811e0e3d0ff84b79` plus patch
`ce5b7ebd705db89e7258b615b0d97608fd5322f54ba6d060e9dd6ff7d35066b8`
passed both selector cuts with either original member missing. The cold
survivor returned the exact file, refused a different blank candidate,
and resumed the same replacement GUID. The writable successor preserved
the live file, retained snapshot and a new file synced before export.
Retry converges the pair on the already mounted survivor's selected
receipt, then repeats the receipt inventory and readback checks. It does
not choose the candidate's higher generation.

Use a dynamically linked, unstripped CLI for these additional modes:

```sh
python3 validation/missing-mirror-rebuild/run.py "$cli" "$scratch" selector-before
python3 validation/missing-mirror-rebuild/run.py "$cli" "$scratch" selector-after
python3 validation/missing-mirror-rebuild/foreground.py "$cli" "$scratch" "$selector_log" --direct-reads --hold-authority selector
```

The selector hold stops only the writer's exact fallback witness write.
It requires both readers to enter during the hold, neither to finish
before release, and both to return exact bytes afterward. All unchanged
preparation holds, blank/prefix owner cuts, 22 near-full rows and 60
focused Pool/Store tests also passed. These are development results;
no selector repair cut, device power cut or installed bundle is qualified.

| Guest artifact | SHA-256 |
| --- | --- |
| Development build manifest | `61255c61d700a14721f942700079711b58b180994181217695715a252f15b8eb` |
| Selector cuts, first member missing | `4c2d8775e602d89c641b2cac2e56dac9e08051eae9370fcdbb11a4262e6cb58e` |
| Selector cuts, second member missing | `4f09cb386f54e89b48d905d9746593f70f87d468c888c677e963b88648f8517c` |
| Held fallback selector | `e4d37b6a5ee205551d04c39f79a7a11c53ea354b5a52cfc866f94f484ec6b251` |
| Unchanged preparation holds and refusal controls | `194ab51bb258d7f08335b316a2304db85ea34da9c4f9e51f9534a048bf60e2be` |
| Near-full sweep | `c1d50a21e1f6f438f5b82a9c87534f82a3410558784dfe5446ff81d2f9362bd8` |
| Blank and receipt-prefix owner cuts | `7cba37ea06ab4bc36886fc1f9b2aec579ad43c1e6bfb421b0563191ebde66308` |
| Focused Pool/Store test log | `bb51c0feb26cf57e9001cca8ba1cab6d501a5890dc4725f5188a00d08eef2013` |

## Signed FUSE repeat on 333038d3e

Both owner cuts passed with the CLI from the [signed, disconnected receiver](../offline-transfer/README.md#offline-verified-333038d3e)
for `tidefs/tidefs@333038d3e` on host Linux `6.8.0-147-generic`. The first
rebuild did not acknowledge completion. In both cases the recovery-only
mount read the exact live file before retry, refused a different blank
candidate without changing the members, and completed the retry with the
persisted candidate GUID and 58 verified receipts. A writable successor
read the exact live file and retained snapshot, passed scrub, and synced a
new file that matched after export and read-only reimport.

Rocq checked the three `MissingRebuild` models on this revision. They
cover predecessor evidence, read admission, and the scoped recovery
writer. Their results do not establish device persistence or the Linux
carrier behavior observed above. The test stopped the owner process,
not the kernel or physical drives.

| Artifact | SHA-256 |
| --- | --- |
| Blank-candidate cut | `5f8dfb80421d6b8817c6ad57999b5821464a28db2f5dc5c58fb4a77d6bc37848` |
| Receipt-prefix cut | `8c4f69555345b468e791143d2df9bd126332d0638a8e1b22bd28affbbae5026d` |
| Rocq log | `b53f5e9a5fae4875584d1a750dd926c27fd1a79d64d5bff209c400018fc0676e` |


### Reader handoff across fallback selection

`--hold-authority selector-rearm --direct-reads` parks the writer at the
fallback selector witness, starts a pre-opened direct read and a fresh
lookup/open/read, then holds the next fallback dependency barrier. Neither
reader may complete until selector release; both must return checked bytes
before the second hold is released, while the rebuild still owns the Pool.
The baseline failed this boundary. In the revised engine, the early view
and versioned wake let a read or GETATTR retry against freshly authenticated
authority without holding a pin while asleep. FUSE can dispatch GETATTR
before the pending READ, so updating only the data path fails this test.

The unoptimized integrated build on base `11609473a` passed the two holds
and all nine paced/held/refusal rows. Longest loaded reads were 745–750 ms
on the previous development build and 53–181 ms on the revised one;
first new durable writes were about 1751–1754 ms and 1804 ms respectively.
These are development comparisons, not latency parity or release evidence.
The same code also passed 22 raw and file-backed near-full rows and all
four owner cuts around the fallback selector, with either slot missing.
The hold does not qualify machine or device power loss. Full-namespace
reauthentication during fallback re-arm and queued unsupported operations
remain outside this focused fix; raw recovery reads still serialize.

| Guest artifact | SHA-256 |
| --- | --- |
| Integrated development build `build.sha256` | `e8fcb5480576579214cf97bcbd5ca56217912f1dc802a2a571813ac67fb63c81` |
| `handoff4-crossing-both/checks.sha256` | `a6ebdacaaa8296198614f0d7af8ad42bbb424a18a4deb79556f03121ba174aaa` |
| `handoff4-foreground/checks.sha256` | `2767c6c84ff9600e548bd31ff9b5416117617a32ccff67d6923378669ecc43eb` |
| `handoff3-floor/checks.sha256` | `142432ee6b6a82d384f197c5f0865dfc30d03e19e99c9fe51b8d41d663219e0c` |
| `handoff3-selector-fix8/checks.sha256` | `650a5122e2676f332180a78c487277e26207741b16e5fa6f43e5230bd6a59c9a` |
| `handoff3-selector-second8/checks.sha256` | `e69e68584a8993547e4d012e76eb14e4a40defb614b1ced827bb046470d0f6d9` |

### Installed pending rebuild status on 837133f1f

On December 19, 2026 the stock `837133f1f9399619a0ba1ac12d70bfb579d8d2a4`
CLI from the disconnected QA install repeated all four `foreground.py`
histories below without changing the fixture. The mount ran on QA Linux
`7.0.0-44-generic` in a private namespace, with regular-file members.

With either original slot missing, `device status` reported `pending`,
`complete=false` and `objects_rebuilt=0` while the candidate payload
barrier was held. Both the pre-opened direct reader and a fresh open read
exact bytes before release. Candidate swap and candidate sync error each
refused before publishing a successor receipt. Cold retry retained the
same replacement GUID; a new writable import verified the live file,
retained snapshot and scrub and synced a new file for cold readback.

All four rows exited zero. Logs and observations are retained in
`exact-837133f1f-rebuild-status.0uWZMA`; the check-list SHA-256 is
`bc212301d0abe020bc6c8f212d89f6d5ee2517992d4873c1124cba22d576724f`.
This verifies status and recovery under the injected refusals, not raw
block copy progress, matched performance, or physical interruption.

### Installed pending rebuild status on be9dd2b85

A fresh disconnected receiver verified all 42 paths of the
[`be9dd2b85` QA package](../offline-transfer/README.md#installed-managed-fuse-root-remount-on-be9dd2b85).
On Linux `7.0.0-44-generic`, the unchanged `foreground.py` fixture used
`--direct-reads --hold --require-progress --private-copy-refusal` for
both `swap` and `sync-error`, with each choice of missing member. This
used scratch regular files on VM102, not a physical rebuild bench.

All four rows passed. With the candidate payload barrier held,
`device status` returned `pending`, `complete=false` and
`objects_rebuilt=0` through the live owner. Both a pre-opened direct
reader and a fresh lookup/open/read completed with exact bytes before
release. The refusal kept the same pending status and preserved the
survivor and the original candidate bytes observed during the hold.
Cold retry used the same replacement GUID and verified every rebuild
receipt. A fresh writable import reported `Online` and `ReadWrite`
with the expected member identities, checked the live file and retained
snapshot, passed scrub and recovered the first synced new file on a
fresh read-only import. This checks honest progress and exact recovery;
it does not establish a performance target or physical persistence.

The first wrapper passed a file path where the fixture requires an
existing log directory. All four attempts stopped at fixture preflight,
before mounting. The corrected wrapper used the same package and fixture.

| VM102 artifact | SHA-256 |
| --- | --- |
| Fixture manifest | `7d5d8aca54685fbdf1091424305ed3f0bcfbbb6cc19b0d28b1928297452d3671` |
| Installed evidence (37 entries) | `23f3a56a3674940c96c39a50ac54e05c9d36100608c0956821628b702e15af45` |
