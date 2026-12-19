# Mounted volume preparation

Run `instrument.py SOURCE flush-map` to pause immediately before map
encoding. Use `flush-map-serial` on the baseline and `flush-map-overlap`
on the candidate with the same empty, single-level volume. The
`flush-map-existing` control first commits a prefix, so FUSE sync must
still wait during map encoding. Run `flush-map-plain` without the gate
to verify the write and its neighboring holes after reopen.

Run `instrument.py SOURCE flush-map-top` for `flush-map-two-serial`
and `flush-map-two-overlap`. The write crosses the 256 MiB radix
boundary in a sparse volume. The gate holds the level-one parent,
after both child nodes were prepared. `flush-map-two-existing` first
commits a prefix and must still wait. `flush-map-two-plain` checks exact
bytes on both sides of the boundary without the gate.

Run the same `flush-map-two-*` cases with `instrument.py SOURCE
flush-semantic` to pause encoding the volume root after map preparation.
Only the candidate with an empty map should let FUSE finish during the
hold in those two-level cases. Use an uninstrumented build for
`flush-map-two-plain`.

Use the `flush-map` gate with `flush-map-flat-rewrite-serial` and
`flush-map-flat-rewrite-overlap`. Both start with a committed flat map,
discard the only populated block in one leaf, and write into a third leaf.
The untouched leaf must retain its data. Run `flush-map-two-existing`
with the same gate as the guarded control on the flat-only candidate. Run
`flush-map-flat-rewrite-plain` without instrumentation to check recovery.

To check packing during a real member sync, build both discarded-after-use
source copies with the `flush-pack` gate. Add `--pack-during-sync` to
`flush-map-flat-rewrite-serial` on the baseline and to
`flush-map-flat-rewrite-overlap` on the candidate. Repeat with `--mirror`.
The candidate reaches the pack gate while FUSE's member sync is held.
Releasing packing alone must not let either request reply. Check the FUSE
file, changed volume data, neighboring holes, and untouched leaf on reopen.

To hold the actual committed map read instead of the successor encoder,
use `flush-map-flat-rewrite-read-serial` on the control and
`flush-map-flat-rewrite-read-overlap` on the candidate. The runner uses
`stall.c` against an exact map payload offset; use ordinary installed
binaries without `instrument.py` for these two modes.

`flush-map-branch-serial` and `flush-map-branch-overlap` hold the actual
child read of a two-level map. Dirty edits discard one block and write a
different leaf in the same branch. `flush-map-two-branches-serial` and
`flush-map-two-branches-overlap` edit a second branch and hold its child
read. `flush-map-three-branches-serial` adds an edit in a third branch and
still waits. Reopen checks the changed data, holes and untouched data.

### Hold deeper predecessor map reads

Use the uninstrumented CLI with the fixture's `stall.c` read hold. These
modes vary the sparse volume capacity while keeping the staged edits and
physical bottom-node hold the same. In the two-path cases the hold targets
the second bottom node.

| Map shape | Baseline `609b5df23` | Candidate `206ec0ed1` |
| --- | --- | --- |
| Three levels, two bottom paths | `flush-map-three-level-two-branches-serial` | `flush-map-three-level-two-branches-overlap` |
| Four levels, two bottom paths | `flush-map-four-level-two-branches-serial` | `flush-map-four-level-two-branches-overlap` |
| Five levels, one bottom path | `flush-map-five-level-branch-serial` | `flush-map-five-level-branch-overlap` |

On Linux `7.0.0-44-generic`, unrelated FUSE sync finished before release
in all three candidate cases and waited in all three baseline cases.
`flush-map-five-level-two-branches-serial` still waited on the candidate:
its paths need six objects. `flush-map-two-branches-overlap` still overlapped.
No FLUSH replied early. Reopen verified the FUSE file, changed blocks,
untouched data and holes in every case. The candidate CLI SHA-256 was
`efc361956044e4d9770b7d5f7b3e943513ef043c58ebc55cea75169e7389d1a9`.

Run `flush-map-six-level-branch-serial` and
`flush-map-five-level-two-branches-serial` on the four-descendant baseline.
Use the corresponding `-overlap` modes on the five-descendant build. The
`flush-map-six-level-two-branches-serial` control needs six descendants
and waits on the five-descendant build. On the six-descendant build, run
`flush-map-six-level-two-branches-overlap` for the same 256 MiB split.
`flush-map-six-level-outer-branches-serial` and
`flush-map-six-level-deep-branches-serial` move the split to 64 GiB and
16 TiB, requiring seven and eight descendants. They wait on the
six-descendant build; use the corresponding `-overlap` modes on the
eight-descendant build. `flush-map-six-level-top-branches-serial` (4 PiB)
and `flush-map-six-level-last-branches-serial` (1 EiB) need nine and ten
descendants and wait on the eight-descendant build. Use their `-overlap`
modes with the full two-path verifier. `flush-map-six-level-last-branches-short`
injects a short read at the same second bottom node and checks that the
guarded path rereads it.

Run `flush-map-six-level-three-branches-eight-serial` on the two-path
build and `flush-map-six-level-three-branches-eight-overlap` with the
shared verifier. This holds the third bottom node. The same comparison
works for the shallow `flush-map-three-branches-{serial,overlap}` modes.
`flush-map-six-level-three-branches-nine-serial` still waits because
three or more paths share the eight-descendant limit. Verify that FLUSH
does not reply early in the hold modes and check exact FUSE and ublk
bytes after reopen.

Add `--mirror` to `flush-map-five-level-two-branches-serial` on the
baseline and to `flush-map-five-level-two-branches-overlap` on the
candidate. On the candidate, repeat with `--short-peer-map` to check
guarded fallback. For the ten-descendant two-path map, use
`flush-map-six-level-last-branches-serial --mirror` on the eight-descendant
baseline and `flush-map-six-level-last-branches-overlap --mirror` on the
build with the mounted two-path extension. Repeat with `--short-peer-map`.
The `flush-map-six-level-three-branches-nine-serial --mirror` control
still waits: more than two paths share the eight-descendant limit. In the
overlap cases, the FUSE sync must finish while the FLUSH is still held.
All cases verify exact FUSE and ublk bytes after export and reopen.

For read requests, use `block-read-node-map-overlap` and
`block-read-node-leaf-overlap` with an ordinary installed build. Each
case holds one exact member read for a clean direct ublk request under a
mounted Pool. An unrelated FUSE file must sync before release, and the
block request must not reply early. Use `-serial` instead of `-overlap`
on the control, where FUSE waits.

To run the leaf case as root on a disposable Linux host with ordinary
FUSE, loop devices, and `/dev/ublk-control`, use a private `SCRATCH`
directory and the installed `CLI`:

```sh
unshare --mount --propagation private python3 validation/mounted-volume-preparation/run.py "$CLI" "$SCRATCH" block-read-node-leaf-overlap
```

Both cases warm data, a hole in the populated leaf, and a hole outside
it. Damage to the map must refuse all three reads. Damage to the leaf
must refuse the first two without changing the request buffer, while
the absent leaf still returns zeros. The runner restores the damaged
byte, checks readback again, and verifies both carriers after export
and reopen. The hold measures progress, not uncontended performance.

Add `--mirror` to both leaf runs for a matched two-member comparison.
On the candidate, also run `block-read-node-map-overlap --mirror` and
`block-read-node-leaf-overlap --mirror --short-peer-map`. With one
copy damaged the same descriptor must still read from its healthy peer.
With both damaged the affected reads must refuse. Restore both bytes
before the exact readback, export and reopen checks.

Add `--read-map-level 5` for the deepest one-leaf walk. Compare the
mirror leaf hold on the baseline and candidate. The candidate must
also overlap with a short peer read of the bottom map.

Without `--mirror`, use `block-read-node-leaf-serial --read-map-level 5`
on the flat-only baseline and `block-read-node-leaf-overlap --read-map-level 5`
on the candidate. Use `block-read-node-map-overlap --read-map-level 3`
to hold an interior node. Require exact reopen after restoring each
mutated node.

Add `--read-split` to hold the second leaf. With `--read-map-level 3`
(16 TiB), use `block-read-node-leaf-serial` on the one-leaf singleton
baseline and `block-read-node-leaf-overlap` on the split candidate.
Repeat on the candidate at level 5 (1 EiB) and with the default flat map.
The fixture checks that damage to the second leaf refuses the whole
read without changing its buffer, while the first leaf still reads
correctly. For the mirror regression, add `--mirror` to both runs and
repeat the candidate with `--short-peer-map`; with only one copy damaged,
the healthy copy must still work.

For the peer receipt hold, run `block-read-allocation-receipt-serial
--mirror` on the baseline and `block-read-allocation-receipt-overlap
--mirror` on the candidate. A damaged peer receipt must fall back to the
guarded reader. The fixture restores it and checks exact bytes after reopen.

Add `--single-padding same`, `--single-padding left`, or `--single-padding
right` to the single-receipt comparison. These read one allocation with
holes at both ends, either within one leaf or with one hole crossing the
leaf boundary. The candidate must complete the unrelated FUSE fsync
before receipt release and verify the data and zeros after reopen.

For a second receipt hold, use `block-read-pair-serial --mirror` on the
baseline and `block-read-pair-overlap --mirror` on the candidate. Use
`block-read-leaves-gap --mirror` and `block-read-leaves-gap-overlap --mirror`
for the same comparison across adjacent leaves with one hole block. The
candidate must let the FUSE fsync finish before the receipt is released.
`block-read-pair-wide-gap --mirror` retains the guarded path. Each run
checks exact bytes after damaging the peer receipt and after clean reopen.

Add `--outer-padding` to either mirror pair comparison to include a hole
at each end. The padded two-block-gap control must still wait. The
receipt damage and reopen checks include the exact zero bytes.

For a payload hold, run `block-read-allocation-payload-serial --mirror`
on the baseline and `block-read-allocation-payload-overlap --mirror` on
the candidate. The fixture stalls the exact allocation offset on either
member. It damages a byte outside the requested slice: one damaged copy
must fall back to the peer, while damage to both must leave the caller
buffer unchanged. It restores the bytes before export and exact reopen.

### FUSE connection abort

Run `fuse-abort-root` and `fuse-abort-child` on a disposable Linux host in
its own mount namespace, with fusectl mounted. Each arm syncs a file and
a direct ublk write before aborting only its own FUSE connection. The root
arm expects the owner to exit without a signal or `--exit-on-unmount`.
The child arm expects the owner's explicit `pool export` to fail after
block detach. Both require the aborted mount, FUSE connection and ublk nodes
to disappear and the device label to remain `ACTIVE`. Reimport must recover
the exact acknowledged data and then export cleanly. The `plain` arm checks
normal mixed export and reopen without an abort.

The exact default Nix install from `cbf740f1e6dca90770b1bf3eae99c89f073c48a9`
passed both abort arms, `plain`, and `block-read-allocation-receipt-overlap`
on Linux `7.0.0-44-generic`. The installed `a9de69000` control logged an
abort as normal `ENODEV`, stayed alive until signalled, then logged clean
export. The fixed path uses the negotiated Linux abort error and checks
the joined FUSE result before marking the Pool clean. The
[`MixedCarrierExport` model](../../proofs/mount-admission/MixedCarrierExport.v)
checks the shutdown and label rules; it assumes that the negotiated carrier
reports the abort and that the mount inventory identifies the attached mount.
These are not physical power-cut or performance results.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `58f80c36ea97f29c58ee1534bf262b1278cec946cae0dc2080124dd459eab335` |
| Installed CLI | `cc17d40c4ceaa38ed3e2b02b621dbc62fc817163530757f3baa31f84cd687f48` |
| Installed package NAR | `sha256-jX79aE1quqbxlDC0MmGaeGnA76N+7GTz2eddLuMEY+w=` |
| Root abort and reopen | `b5dfffdf46e7c9599ba6eb31a885ba67389efeffe58497e72bdaa55d0257342d` |
| Child abort and reopen | `609d59d28cc9655d1aea573e75e528395f24ac4e300a7686d3fcc88ff6b99ea1` |
| Normal mixed export and reopen | `6dff94ee3105843382ae4ff1f135aac45522b368fb40bff792727a005cd7a9bb` |
| Allocation-receipt overlap | `a8ad16f7f712345eabdc5ee5895b2e5718ba1a0b0c5572fe5c7e780b387f5cda` |

### External FUSE root unmount

Run `fuse-root-remount` and `fuse-root-exit-on-unmount` with the installed
CLI in a private mount namespace. The first case refuses a second root
while the original is mounted. After Linux `umount`, it verifies that the
imported owner remains live. A temporary mount at the old location must
survive a refused remount. Once that path is clear, the same owner mounts
the root at a new path and reads the synced bytes. Clean export and a
fresh import also preserve those bytes. The second case verifies that
`--exit-on-unmount` still stops the owner without accepting a remount.

The `f7cf6de08` control refused the clean remount. The default install
from `65fb2ec0d` passed both cases on Linux `7.0.0-44-generic`. Root FUSE
abort, teardown `EIO`, and allocation-receipt overlap with exact mixed
FUSE/ublk reopen also passed. `MixedCarrierExport.v` checks the remount
admission rule; the carrier tests verify the kernel and owner behavior.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `2cfede251fe76e78d62138161fc427e982d72fa4b2f08905f3c73fe4a49f28c5` |
| Installed CLI | `bb8ed87907694b8133d99c3bad07a550a84febc83634f6663677ca744ddad18f` |
| Installed package NAR | `sha256-2EFl+5L7dfCpzJgDqxjXS3qn0SmwYy7FjQAZsEuLGT0=` |
| Control refusal | `0e24eef998224471b463474511a6b2f873fa70e6e874a6fb1ac57e41e471c48a` |
| Installed root remount | `8c8b58eb7c273faad68ea246c5223b1f2645fc24e2b19b318a09d49fe78fcc84` |
| Installed exit-on-unmount | `ff4356931ec1cf156deee01fa25d35b96dc0a546b9a86e0535fc6dd043dc7931` |

### External FUSE child unmount

Run `fuse-child-remount` with the installed CLI in a private mount namespace.
The root owner starts with `--exit-on-unmount`. After the child syncs a file,
its duplicate mount refuses. Linux `umount` of the child leaves the root
serving. A temporary mount at the child's old path survives another refusal.
Once that path is clear, the same owner mounts the child at a new path and
reads the synced bytes. Clean export and fresh import also preserve them.

The `tidefs/tidefs@6c47b9c14` control refused that final mount because the
child was still registered. The default `tidefs/tidefs@4068b1592` package
passed on Linux `7.0.0-44-generic`. Root remount, root exit on unmount, root
and child abort, teardown sync `EIO`, and mixed allocation-receipt overlap
also passed. Abort and teardown errors still leave the label `ACTIVE` until
successful recovery. `MixedCarrierExport.v` checks which detached carrier
may be replaced; the Linux tests supply the mount and close observations.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `a686b308c0d8e1d04681b0a4da81271173436aaaf4acd92b95adf24713efcc4f` |
| Installed CLI | `55cb55d39f9ec9762b52a69eefa5168a899107100f83ae99ecca703238e6e1b6` |
| Installed package NAR | `sha256-kVyyTKjKIuHHgTi0H/QlBUlk4ZT58nkv2jQtl/1soLI=` |
| Control refusal | `f59bbfb5f819dbda34ab8cb24d1e15b7a4abe58a4ed59cd8b4f05b787d8545c0` |
| Installed child remount | `283c666c1848edd04e9cc7d95474226049608cef7d0a2dc2025a6d8c092f1fc2` |
| Installed child abort | `609d59d28cc9655d1aea573e75e528395f24ac4e300a7686d3fcc88ff6b99ea1` |
| Installed root abort | `b5dfffdf46e7c9599ba6eb31a885ba67389efeffe58497e72bdaa55d0257342d` |
| Installed teardown sync error | `13f388dafe372749b4e9655c5e1ee55fdd38defb51460ddd18f191b999742834` |

### Live dataset mountpoints

The `fuse-root-remount` and `fuse-child-remount` cases check `filesystem
list --pool POOL --json` before unmount, after Linux `umount`, while a
replacement `tmpfs` covers the old path, and after remount. The detached
dataset stays listed with a null mountpoint. Unmounting the child leaves the
root listed at its original path. After remount, the row shows the new path
and the filesystem returns the same synced bytes.

The `tidefs/tidefs@4068b1592` control still listed both former paths after
unmount. The exact default package from `tidefs/tidefs@f0ca67e3c` passed
both cases on Linux `7.0.0-44-generic`. Root exit on unmount and the mixed
FUSE/ublk allocation-receipt overlap case also passed. Three focused list
unit tests passed, including committed rows without a capacity sample.
`MixedCarrierExport.v` checks the identity rule, not Linux mount discovery
or visibility after the observation.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `ceca237c89b50f6aec2064065486311e6d637b78eb476aa48ea54a51c4afd3a5` |
| Installed CLI | `eb39969212ae4787f8a506354e21dc4c775be1940439b5c3b59babac7146b0cf` |
| Installed package NAR | `sha256-JWh3O5L+9jOkQ+KLU42OxKqJ42hECFr2YaYy17zN4xA=` |
| Control child listing failure | `a92177137bf19a09a102f6ed60dfcc5481702baf442183c76c97e113beb37884` |
| Control root listing failure | `11d61a5847c7ec205fc6a44f0801b8a24f267b0e55383f0c10f5dbd7be88e2ca` |
| Installed child listing and remount | `283c666c1848edd04e9cc7d95474226049608cef7d0a2dc2025a6d8c092f1fc2` |
| Installed root listing and remount | `8c8b58eb7c273faad68ea246c5223b1f2645fc24e2b19b318a09d49fe78fcc84` |

### Repeat a read-only Pool import

Run `pool-read-only-reimport` with the installed CLI in a private mount
namespace. An explicit `pool import --read-only` must refuse a writable
owner both by name and with the member and current mountpoint specified.
An unqualified repeat still reports the same owner. After a synced write
and clean export, a fresh read-only import returns the exact bytes and
Linux rejects a new file with `EROFS`. Repeating import against that owner
works with or without the explicit read-only restriction.

The `tidefs/tidefs@f0ca67e3c` control returned success against a writable
owner. The default `tidefs/tidefs@e0fe3089d` package passed on Linux
`7.0.0-44-generic`. Root and named-child remount checks also passed.
`OperatorLifecycle.v` checks the access decision, not the kernel's write
refusal. This gate exercises local FUSE, not clustered owners or timing.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `5f12537b27a5e827a83bcf86cb7675b5b1a9502796c95bf9768d088e17578129` |
| Installed CLI | `becab6141c75a5b078f64041b6f118555177b30b4e1a2b886057218cd0e2d180` |
| Installed package NAR | `sha256-8+1TXPBoZ61gLlPrAoNSUoGU6XlGG/GwOEqahjr1YkU=` |
| Control false success | `8d98b2d56566b6b44cb550fd8efe7fc6b295f09fa837790b35b3f26132e742cf` |
| Installed refusal and reopen | `87323fbceaa7a70e98dcb1eecb42935247515f57c474356f9d25674716e233e0` |

### Export with a FUSE bind mount

Run `fuse-bind-export` with the installed CLI in a private mount namespace.
The fixture binds a subtree of the root filesystem and then of a named child.
Each alias makes `pool export` refuse before detaching either carrier. The
alias stays readable, and the same owner answers status. After the aliases
are unmounted, export and fresh reopen recover the exact synced bytes.

The `tidefs/tidefs@e0fe3089d` control timed out waiting for the alias. The
default `tidefs/tidefs@73df26c92` package passed on Linux `7.0.0-44-generic`.
Root and child remount, root exit on unmount, child abort, destroy-sync
`EIO`, and mixed FUSE/ublk allocation-receipt overlap also passed.
`MixedCarrierExport.v` checks preflight refusal, not namespace visibility
or an external mount racing the check.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `2ba851fe8225c3de41bb231d5e8831a20b0b26169bfdb590b2adb82b444d33ef` |
| Installed CLI | `70dc8ffc88d9555645966e420034258fe3ec6477c3292e043ee5fc57dcff7b58` |
| Installed package NAR | `sha256-fYR5J/EGNyh8xhVDKXwxuc42WynMxMFYGxET0OJM58A=` |
| Control export timeout | `008e9fae02e1b0274eacfd58f90c77a1d5240cd80ed9bd2bfb5a479f40a20e56` |
| Installed refusal and retry | `09549e11dda4816506248f5be81f6a69a7cadc85ed272577ffc39e4753c8f5d5` |

### New status during local owner shutdown

Run `mixed-signal-drain` with the installed package in a private mount
namespace. Hold a FUSE alias in a second namespace and keep a named ublk disk
open. Signal the owner and wait for an independent idle ublk disk and its slot
to disappear. A new `pool status --json` must return an owner-unavailable error
within three seconds. The Pool label must stay `ACTIVE`, and the busy disk and
FUSE alias must still accept and sync writes. Release the references and check
a clean export and exact data after fresh import.

The `tidefs/tidefs@242efb72c` control did not reply within three seconds.
The default Nix install from `tidefs/tidefs@2518395ff` passed on Linux
`7.0.0-44-generic`. Root and child remount, external root unmount with automatic
export, foreign-alias admin retry, FUSE destroy `EIO`, and child abort also
passed. Both KVM owner-handoff runs preserved accepted export replies and
verified exact data on a fresh boot. `LocalOwnerEndpoint.v` checks that closing
the listener neither admits new clients nor changes accepted streams or Pool
custody; socket behavior is a platform assumption tested here on Linux.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `f77de8bacce989fba11c53a89d8799138dddfeb477b64fffa08fbba0146647ce` |
| Installed CLI | `8539b1c2a7dbdddc0173622f125ee230eee3ba2790e9d58cb80464b6a9ab4340` |
| Installed package NAR | `sha256-ajt3bJBdr694lJ5ljX472auRP57cummf559SQEQy7+o=` |
| Control timeout | `fdd83198cab707f4959a2787b65a5c070c4ed28b7b03d0831507f32f13803e4c` |
| Installed refusal and reopen | `b77e5078d5fdf8e930fe6f2cb101a8bd22086cb34247c2e389b4a9bb2b16d19b` |
| FUSE and ublk handoff logs (same markers) | `cbb43ca0fe4daebf670c2ee9c5785b5e79f136576ae179fccec10b9c8f168c59` |

The extended gate also connects an admin client before signaling, waits for
the server to accept that socket, and sends `pool set` only after the idle disk
stops. The `tidefs/tidefs@2518395ff` control returned success and changed
`perf.write-workers` from `2` to `3` across reopen. The default Nix install from
`tidefs/tidefs@3b1f85932` refused the edit and reopened with `2`. File and
volume bytes remained exact, and both KVM owner-handoff runs preserved export
replies for requests already dispatched. `LocalOwnerEndpoint.v` checks this
distinction; it does not bound either carrier drain or work already dispatched.

| Late-request evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `1d6ca5d364e5b2850cef485d1e2931ae08b825ff3c6f9b6c97a80ab066609ced` |
| Installed CLI | `cd32dca5f0a5595ecdccd745200dfe3393739f4de4f83edf1b40c7c73326eae5` |
| Installed package NAR | `sha256-/Ekg+uJ5w/jl18wjisv3CSTZqdWu5xml9PrNLS2FmDs=` |
| Control persisted edit | `ac8db67c6d6bf850ef9b1771df46467e6354361a7c7284be47daf2587b707cd9` |
| Installed refusal and reopen | `5093ab7a73c8977e1dac6e90b7f824821e61400cb872c215ed8291a6aac8644f` |

### Drain a detached local FUSE carrier

Run `fuse-detached-drain` with the installed package in a private mount
namespace. A second namespace keeps a bind mount after `pool export`
detaches the original root, and in a separate case after `filesystem
unmount` detaches the named child. Each request returns a retryable error
within the fixture's four-second deadline. The same owner remains live, a
retry leaves a replacement `tmpfs` at the old path untouched, and the bind
mount can still write and sync. Remove the alias and retry. Clean export
and a fresh import recover the exact bytes synced after the timeout.

The `tidefs/tidefs@9052530a` control detached the original root but did not
reply within four seconds. The default `tidefs/tidefs@242efb72c` package
passed on Linux `7.0.0-44-generic`. Same-namespace alias refusal, root and
child remount, root exit on unmount, teardown `EIO`, child FUSE abort, mixed
allocation-receipt overlap, and ublk deadline admission also passed.
`MixedCarrierExport.v` checks when a detached session can be taken for join.
The runtime bounds the managed admin wait for session termination, not
normal unmount itself, all storage teardown, or signal-driven shutdown.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `a100e8e047b93f61381dc13224cfc93f5aac7aa469ab9c4f41dd0f83ca5aff7c` |
| Installed CLI | `85e2188c50549c5ae3c322fc9bc9593e5277748c70caded874559a7715fce992` |
| Installed package NAR | `sha256-/bjYN2Z1Cv71QFtBQ6lY5P+tY+zpx4bLKsuGIF/rzS0=` |
| Control admin timeout | `c8840ccac686e86107004f05ccb2f7da10d26d068d472e92deceab03735cabf5` |
| Installed refusal, retry, and reopen | `31acff2e476595677226fb5f8a0859cca45077db741cf2078d85ea335a7daf9e` |

### ublk drain deadline admission

Run `named-ublk-drain-deadline` with the installed package in a private
mount namespace. The mounted owner and offline named attach reject zero,
301 seconds, and `u64::MAX`. The offline refusals leave the full member
image unchanged. Direct-image serve also rejects `u64::MAX` without
creating the requested backing file. Neither carrier leaves a ublk slot
behind. A mounted attachment at one second writes and syncs a block,
exports, then reopens the exact bytes on a fresh attachment at 300 seconds.

The `tidefs/tidefs@73df26c92` control started a real disk with 301 seconds
and drained it on client exit. The test did not submit the overflowing value
to the control. The default package from `tidefs/tidefs@9052530a` passed on
Linux `7.0.0-44-generic`. FUSE bind-mount export refusal and the mixed
allocation-receipt overlap gate also passed on that package.
`ServePreflight.v` checks the range and refusal-before-open model, not the
kernel's stop behavior or the elapsed time of every shutdown stage.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `487f60769ce18ef6c85eddcc8088d5fa12e3930c5153cdcced93cad43280094e` |
| Installed CLI | `feb07ae67f7b80b79a2200533a8aa9091a8c4a0c50ffc477d6a9b55bb5063405` |
| Installed block daemon | `e26d9714eb9fe0d2722f25f0a0b39de69f069d1e9f0042480a89d6a6188ccf36` |
| Installed package NAR | `sha256-lASDF3ehKydql4ZjNQn63ftnuD8tpDd+OQH48i7goh0=` |
| Control admitted 301 seconds | `9d3640ccc1cc073b1c24b3e05eb650abe290333bc9190a4f0280e07275fd7490` |
| Installed refusal and reopen | `6367121485bc62d7fc6727798ee4a2559ba4487db358a8e0c8776c3d1db5a957` |

### FUSE teardown sync error

Run `fuse-destroy-sync-error` on a disposable Linux host in a private mount
namespace. The gate syncs a file through an ordinary FUSE mount. During
`pool export`, it returns `EIO` on the first member sync in the FUSE
teardown, not in the later Pool close. It checks that both the owner and
export caller report the original error, the label remains `ACTIVE`, and
reimport reads the exact acknowledged bytes before a clean export.

The installed `0a7303ef7` control preserved the recovery fence but failed
this gate: the original `EIO` was only in the owner log. The exact default
Nix install from `9d90dab31c4bac1207ed6b91420b446dd79d8a46` passed on Linux
`7.0.0-44-generic`. Root and child abort, normal mixed export and reopen,
and the KVM secondary-close retry and fresh-guest recovery also passed.
`MixedCarrierExport.v` checks that the first teardown result survives a
normal disconnect; the supported carrier supplies the actual result.
This does not test physical power loss or performance.

The adjacent explicit-unmount fixture uses real FUSE mounts on disposable
file members. From the repository root, run it with root mount permissions
and a fresh private `/run`:

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=8m tmpfs /run
  mkdir /run/tidefs
  exec python3 -B validation/owner-cache-scan/root_unmount_close.py "$@"
' sh TIDEFSCTL SCRATCH
```

The fixture injects `EIO` only during FUSE destroy. It checks that a failed
root close stops the owner without a clean export, then reads the synced
bytes after reimport. A busy root and a healthy root detach leave the same
owner available. A failed child close leaves the root attached but may
fence I/O. Use `--reference` with the old CLI to check the retained rootless
owner. This is not a block-device or power-loss test.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `1638c498c6e1af0132cc52c3ece86a7c4385171f91b6d14264300737ddd68c6c` |
| Installed CLI | `d637693de9cd3f0d704fc7ed565ffac4631acb10b4566f2de21e399b531be694` |
| Installed package NAR | `sha256-nJze0AlQbGTbcrn/2Aoo6TBWK1NNQBqkqJbzuKWFwgo=` |
| Control missing the original error | `52b06ea1de0b98ef9ab697fe15a15ae56874191279e0ef05080eec5fdf8e7838` |
| Teardown error and recovery | `13f388dafe372749b4e9655c5e1ee55fdd38defb51460ddd18f191b999742834` |
| Secondary-close retry and fresh guest recovery | `6421fe8eb92fe2e4102e898368b62cd1aba735e9beeda3535f10f1b156e971e8`, `2af6e13bafb4e69464d6406528059402e781921da1fe20e61a94bd1b095eb910` |

### Pool integrity check limits

Run `pool-integrity-limits` with the installed CLI in the same private
mount namespace. It syncs a file through FUSE, checks the live owner,
exports the Pool, and checks the explicit member offline. A zero record
limit, a one-byte limit, and both limits together must return status 2
without a verifier report. Without limits, both full checks succeed. The
runner hashes the member before and after the offline checks, then
reimports the Pool and compares the file bytes.

The `cc164af0` control returned success and verified a content chunk
with a zero record limit. The default install from `f7cf6de08` passed the
new gate on Linux `7.0.0-44-generic`. Allocation-receipt overlap, mixed
FUSE/ublk reopen, root FUSE abort, and teardown `EIO` also passed on that
install. The owner regression test holds a filesystem borrow to check
that a limit is refused before verification. An existing assertion about
`statfs` availability after publishing an invalid development root still
fails on both the candidate and the unmodified `5688a78f4` parent; that
diagnostic behavior is unchanged.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `c70cb140a08b2d1abfb752b1f3d133022e717d5450cebd884aba298b98c69c33` |
| Installed CLI | `f6dcf212bba14b070a149371061796ed5549375d0d15a007636128aa876ccb2e` |
| Installed package NAR | `sha256-E5UoLnmd7F+k9xXrLBZVt2PI1eTq9usVfC2zlmRKeVc=` |
| Control verification despite zero limit | `2ab6b683a4ee89ec263f9e14f855a6ba5009da30662b09bf38e8c002d06f680e` |
| Installed live and offline checks | `7b31b767062e112ca63fd1d365a4f3d8eb9bfb2b33ba2e73e963be3732961d85` |

### Hold the allocation receipt

Run `block-read-allocation-receipt-serial` on the `d63a3f7a8` control and
`block-read-allocation-receipt-overlap` on installed `7a499b901`. The
runner locates a committed receipt by the allocation's exact key. It
holds the first read of that receipt while a separate FUSE file syncs.
The control waits; the candidate can finish the FUSE sync without
replying to the held direct block read. The fixture then damages the
receipt, verifies exact guarded fallback, and damages part of the same
allocation outside the caller's requested slice. That read must fail
without changing the caller buffer. Restoring both bytes, exporting and
reopening must return exact data. Dirty and pending-read controls use
`block-read-dirty-overlap` and `block-read-pending-overlap`.

These checks passed on Linux `7.0.0-44-generic`. Coq checks the mounted
walk and detached whole-allocation conditions; the Linux fixture checks
the actual I/O and errors.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Landed source archive | `9de03a6d5eed7f9bb29a41eaecdd751a778eae2fa411c1f2ed579e92b2842685` |
| Landed installed CLI | `b5ea266b5cbbd00e2cda911cb22edecf648a5306483d5e87e5729c0ed248a4ae` |
| Landed package NAR | `sha256-L05La4g+9JtiR3zMvCspKbqVQU5L+QpTf2BYCA7hhRk=` |
| Installed control log | `3328c6fcecda7a73de9c57c8937b983606e1d555367d6dfaf6d0915b916e1d6c` |
| Landed receipt hold and damage log | `a8ad16f7f712345eabdc5ee5895b2e5718ba1a0b0c5572fe5c7e780b387f5cda` |
| Landed dirty-read log | `1e42adb93cd3c5256748e94cda9c0e2aa01dcc6e26d9cb61705e3b44820c6453` |
| Landed pending-read log | `098eeb82bb87f184427fe5d4f3cd55279e72b002e93038fd598ceb3892b257bc` |

### Matched allocation receipt reads

The exact default Nix installs from parent `83f78fe53` and landed
`7a499b901` used the same warm direct-read workload as the map and leaf
run below. Three rounds rotated both TideFS arms and OpenZFS 2.4.1 on
Linux `7.0.0-44-generic`. All nine runs reopened and compared all 64 MiB;
both TideFS arms also checked the mounted FUSE guard in each round.

| Round | Arm | 4 KiB IOPS / p95 | 32 KiB IOPS / p95 |
| ---: | --- | ---: | ---: |
| 1 | Parent | 1,825.063 / 0.760 ms | 1,742.719 / 0.783 ms |
| 1 | Landed | 1,895.357 / 0.675 ms | 1,681.449 / 0.845 ms |
| 1 | OpenZFS | 8,245.902 / 0.187 ms | 7,208.271 / 0.215 ms |
| 2 | OpenZFS | 7,790.725 / 0.187 ms | 7,324.263 / 0.197 ms |
| 2 | Landed | 1,870.663 / 0.629 ms | 1,753.773 / 0.705 ms |
| 2 | Parent | 1,753.800 / 0.823 ms | 1,546.505 / 0.939 ms |
| 3 | Landed | 1,926.937 / 0.633 ms | 1,777.394 / 0.706 ms |
| 3 | Parent | 1,813.721 / 0.681 ms | 1,791.706 / 0.647 ms |
| 3 | OpenZFS | 8,128.382 / 0.224 ms | 7,954.996 / 0.218 ms |
| Median | Parent | 1,813.721 / 0.760 ms | 1,742.719 / 0.783 ms |
| Median | Landed | 1,895.357 / 0.633 ms | 1,753.773 / 0.706 ms |
| Median | OpenZFS | 8,128.382 / 0.187 ms | 7,324.263 / 0.215 ms |

The landed 4 KiB median was 4.5% higher in throughput and 16.7% lower
in p95, with the same direction in every pair. The 32 KiB pairs were
mixed. Variation exceeded 5%, including in the reference, so the
comparison does not qualify a performance gain or parity. The fixture
observed no lower-member block read commands during the warm timed
interval; it did not measure raw member read calls or their CPU cost.
The landed arm still reached only 23–24% of OpenZFS throughput with
3.3–3.4× its p95 latency.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Exact parent source archive | `19f7571f46cb90ce926381165dc1dfe175902afb24db3a73c219ea14eb63ef14` |
| Exact parent installed CLI | `2b5ba8bf027cbeeef5fbacdfe34cb1765a5ddfd6e4b77890d6ffff6b67a9e250` |
| Exact parent package NAR | `sha256-89dq8hjMhBRKParJAVNOzzrkfXTCsMKUDmnRCOt2Cc0=` |
| Three-round timing log | `386a45a88ad0be6651700a36e8e5f171bd70b5e2d5969728dc4b1cb004f2714d` |

### Retained raw frame trial

The installed `7a499b901` trace covered 192 exact 4 KiB reads through an
ordinary mounted volume. Every read issued seven member `pread64` calls
and checked six frames. Verification of the 36 KiB allocation took a
median 81 µs within the traced read; the small frames took 4–5 µs each.
The trace added overhead (median client read 378 µs versus 279–298 µs
without tracing). These are attribution measurements, not parity timing.

The trial `a6c4f2b04` kept one verified frame per raw member. It still
reread the whole frame and checked the current receipt and full payload
digest. It skipped repeated wire verification only if the fresh header and
tail matched the saved bytes at the same indexed location. The exact
installed parent `a9de69000` and trial both rejected warm body, header and
trailer damage with the receipt intact, left the caller buffer unchanged,
and returned exact data after restoration and reopen.

Three rotating rounds per workload used the same mounted direct-read
fixture and OpenZFS reference as above. All 18 runs checked the full 64 MiB
on reopen; the TideFS runs also checked the FUSE guard. The established
workload permutes offsets over the seeded 512 KiB. The same-allocation
workload changes only the timed offset to `((i * 13) % (SPAN / n - 1) + 1) * n`,
so every timed request lies inside the first allocation and skips its first
slice. `SPAN` is 64 KiB and `n` is the request size.

| Workload | Arm | Median 4 KiB IOPS / p95 | Median 32 KiB IOPS / p95 |
| --- | --- | ---: | ---: |
| Established | Parent | 1,917.640 / 0.650 ms | 1,840.276 / 0.701 ms |
| Established | Trial | 1,965.759 / 0.634 ms | 1,665.074 / 0.891 ms |
| Established | OpenZFS | 8,026.560 / 0.194 ms | 6,932.079 / 0.224 ms |
| Same allocation | Parent | 1,864.480 / 0.698 ms | 1,888.034 / 0.635 ms |
| Same allocation | Trial | 2,581.181 / 0.508 ms | 2,609.739 / 0.541 ms |
| Same allocation | OpenZFS | 7,553.527 / 0.209 ms | 6,945.124 / 0.225 ms |

Variation exceeded 5%. The established 32 KiB result disqualifies this
trial; the narrower workload is not a substitute. The runtime patch stays
on `session6/mounted-ublk-exact-frame`. No read contract changed on `master`.

| Evidence | SHA-256 or NAR hash |
| --- | --- |
| Installed `7a499b901` trace | `a2d084e2be52c2c6b32d3f6b2f1ab6ab529c80c01db55bbd4451c5893452fb24` |
| Exact parent source archive | `cd770da89304f7edd2a627ed7e6cf59146fde89ecca46c71ad7a982bf96e2be1` |
| Exact parent installed CLI | `afbffbaa0a76def51574031bf310be627c6129bc08bdebe871587702d019d57c` |
| Exact trial source archive | `b104d1d93bdf992ae8f89dea544a1ef7d7f684c49f332849db740c7a9f5884b1` |
| Exact trial installed CLI | `414006594f04f4a85c5146c35e57d31e605cbba02b2bfea14f89c543c20affb3` |
| Exact trial package NAR | `sha256-Xvnijp9Ol/417aM90t4qgUlbKVpGhm3HGQaIZDaj5PA=` |
| Damage and reopen log, both arms | `cde1baba210d06be89f450948ce794bbd55daf5730367b0598af82a2cb4f8a83` |
| Established timing log | `2eb83d8b4669f63fa47375c2dfa19fde7fe11f5bc376e3cea503ddd620593712` |
| Same-allocation timing log | `b6784708d8c92b1e9471296bb955746ef72d4e1fc759c538ad8f52c3f19f941f` |

### Share the open member

The installed `cc164af0a` candidate shares the Store's open file and member
path with each raw source and lease. The old reader duplicated the member
file twice per mounted request: 32 `F_DUPFD_CLOEXEC` calls for 16 exact
reads on installed `006747a3f`, versus zero on the candidate. The existing
lease, generation fence and fresh frame verification remained in place.

Both builds synced FUSE while the allocation receipt read was held, refused
warmed allocation damage without changing the caller buffer, and reopened
with exact file and block bytes. The candidate also passed root and child
FUSE abort and final-sync `EIO` propagation. With new descriptor allocation
blocked in the live owner, both builds still read the exact bytes once the
receipt interposer was disarmed. The earlier failure with it armed did not
isolate member duplication. The candidate passed 1,384 Store unit tests;
three failed with the same assertions on its unmodified parent `7440ee13a`.

The established 64 MiB mounted workload used three rotated rounds. Medians
below are IOPS and p95 in milliseconds. OpenZFS 4 KiB p95 and the trial's
32 KiB p95 varied by more than 5%. The run does not qualify a timing gain.

| Arm | 4 KiB IOPS / p95 | 32 KiB IOPS / p95 |
| --- | ---: | ---: |
| Control | 1,853 / 0.648 ms | 1,791 / 0.663 ms |
| Trial | 1,865 / 0.617 ms | 1,766 / 0.681 ms |
| OpenZFS | 8,187 / 0.189 ms | 7,397 / 0.199 ms |

Keep the runtime and trace at `4392bd8fc` on
`session6/shared-raw-read-handle`; no runtime change reached `master`.
The comparison did not measure allocation or copy totals.

| Evidence | SHA-256 |
| --- | --- |
| Installed trial CLI | `fff43b77c79d8b7b43b3791ba756115d2f514ca8c5b28aa02a50f89a4bdfdc10` |
| Control descriptor trace summary | `18315625813eb0f1620e5ef6e0e600813d0cec0641f856dc091b0373f75d9be4` |
| Installed trial with descriptor pressure and reopen | `81c066c02edef96c04879c489f2b1832fe5dec8ce14126e776501841622ed1d6` |
| Matched timing | `73f31c372c4979d0bff55af85e714b15ae10415df637314b0aaa525f65a9b0e6` |

### Read the header and tail together

The installed `0664855cf` trial changed only the exact published allocation
reader. It issued one positioned vectored read into the existing header
and tail buffers, then verified the same frame and Pool receipt. For 16
ordinary mounted reads, the allocation trace changed from 32 `pread64`
calls on installed `006747a3f` to 16 `preadv` calls. Both rejected warm
body, header, and trailer damage with a valid receipt and left the
caller buffer unchanged. Both also passed the held-receipt overlap with
FUSE sync and recovered exact file and block bytes after reopen.

Two series rotated the three arms through the established 4 KiB and
32 KiB mounted volume workload. All 18 runs checked 64 MiB after reopen;
the TideFS runs also checked the synced FUSE guard. OpenZFS exceeded the
5% noise allowance in both series. These are medians, not parity results:

| Series | Arm | 4 KiB IOPS / p95 | 32 KiB IOPS / p95 |
| --- | --- | ---: | ---: |
| First | Control | 1,481 / 0.953 ms | 1,581 / 0.941 ms |
| First | Trial | 610 / 1.181 ms | 1,500 / 0.969 ms |
| First | OpenZFS | 7,628 / 0.224 ms | 7,103 / 0.252 ms |
| Repeat | Control | 1,697 / 0.808 ms | 1,706 / 0.792 ms |
| Repeat | Trial | 1,805 / 0.687 ms | 1,783 / 0.695 ms |
| Repeat | OpenZFS | 8,288 / 0.181 ms | 7,132 / 0.215 ms |

Do not ship the trial on this evidence. Fewer member calls did not produce
a qualified gain. The runtime patch and trace fixture are retained at
`25ef8e1556c8808955e2bb1c99fe6319fa3eba80` on
`session6/mounted-raw-scatter`. Allocation and copy totals were not measured.

| Evidence | SHA-256 |
| --- | --- |
| Installed control CLI | `1828fcc4d168f6f5b99453c82dc9b78df3d8d5e2d963898be6c80a396b0de147` |
| Installed trial CLI | `aba765332497b5e37ce213999687f15cb75b7650a35b552185bbb9ef034f67ec` |
| Control trace and recovery | `f9ad60f655f235061e093dffc50b8f12a2c8a8d61748e5e91f1f281ae744ce17` |
| Trial trace and recovery | `58eaa84de1069ceb1d3098b5c1b669cced44f724d1b8ee22b794eecb468ca9d3` |
| First timing series | `1317743b08c0c545dcf1b57ea9bb741eaf50539e7d7d4dd011a18658c1f2ceb0` |
| Repeat timing series | `0f61ea8ab4445cf790257550dc80e36968329bfac8fff87836c05b5de364d28b` |

### Matched mounted map and leaf reads

On Linux `7.0.0-44-generic`, the installed `1ecea5f9b` control waited
behind both reads. The exact installed `d63a3f7a8` package passed both
holds and the dirty-overlay and pending-overlay controls. The model in
[`LeasedRawRead.v`](../../proofs/local-root/LeasedRawRead.v) passed `coqc`
and `coqchk`; the landed Pool and daemon suites passed 867 tests.

Timing used installed `1ecea5f9b` and `f16b41983`, which has the same
mounted read change. Each round used a fresh 1 GiB virtio member and
64 MiB volume in a two-vCPU KVM guest on the same kernel. The warm
512 KiB working set was synced before timing. Each size used 4,096
QD1 `O_DIRECT` reads with byte comparisons. The OpenZFS 2.4.1 kernel
reference used 4 KiB volblocks, `ashift=12`, checksums on, compression
off, and `sync=standard`. Every arm verified all 64 MiB after export
and reopen. The TideFS arms also verified their FUSE guard file.

| Order | Arm | 4 KiB IOPS / p95 | 32 KiB IOPS / p95 |
| --- | --- | ---: | ---: |
| 1 | Control | 1,730.207 / 0.790 ms | 1,641.848 / 0.827 ms |
| 1 | Candidate | 1,740.597 / 0.758 ms | 1,703.307 / 0.811 ms |
| 1 | OpenZFS | 7,889.377 / 0.186 ms | 6,916.432 / 0.206 ms |
| 2 | OpenZFS | 7,894.941 / 0.220 ms | 7,106.589 / 0.238 ms |
| 2 | Candidate | 1,770.489 / 0.778 ms | 1,707.049 / 0.791 ms |
| 2 | Control | 1,824.687 / 0.738 ms | 1,706.173 / 0.794 ms |
| 3 | Candidate | 1,608.243 / 0.895 ms | 1,603.789 / 0.939 ms |
| 3 | Control | 1,738.956 / 0.751 ms | 1,770.313 / 0.707 ms |
| 3 | OpenZFS | 7,629.068 / 0.197 ms | 6,975.112 / 0.209 ms |
| Median | Control | 1,738.956 / 0.751 ms | 1,706.173 / 0.794 ms |
| Median | Candidate | 1,740.597 / 0.778 ms | 1,703.307 / 0.811 ms |
| Median | OpenZFS | 7,889.377 / 0.197 ms | 6,975.112 / 0.209 ms |

Candidate throughput medians were within 0.2% of the control and p95
was 2–4% higher. Variation exceeded 5%; no uncontended speed change
is established. The candidate reached 22–24% of OpenZFS throughput
with about 4× its p95 latency. This is not a write performance result.

| Evidence | SHA-256 |
| --- | --- |
| Landed source archive | `0789c05a632631da2a0ffb2854ef4171d50f68e06da34e7fba47560617f96f6e` |
| Landed installed CLI | `e9dffd41c77f1146a4ee3b599f40af2cafead4abba7f2e768938665c6b64ce2c` |
| Timing control CLI | `ba66bcf104c6281d05ad8247be084a11b2c1ae6524c84cc4c311a47326b5af04` |
| Timing candidate CLI | `d8563e4dfb9751d6fe089cf68f321ad7d00c5803c2f5b72b262d6b658671ef38` |
| Landed map hold | `d5abfadbbabe9ac140ccbbce19b6ac6b1ba418962b01c4068b22602fff8d7b35` |
| Landed leaf hold | `34e4b8a22403d6a955b38653e21178ba700606c294e55c6314dd0fc396fdc8ec` |
| Three-round timing log | `7082e8e58e65373ee3a0f8b11c59c393f3c40dd5ef2515c370539a84fcc726fb` |

For a committed two-level rewrite, use `flush-map-top` with
`flush-map-two-rewrite-serial` on the flat-only baseline and
`flush-map-two-rewrite-overlap` on the candidate. A discard and a write
across the radix boundary update two branches; a third keeps its exact data.
`flush-map-two-rewrite-deeper` was the guarded three-level control for that
change. Run `flush-map-two-rewrite-plain` without the gate.

For a committed three-level rewrite, use `flush-map-level-two` to hold
root encoding. Run `flush-map-three-rewrite-serial` on the two-level-only
baseline and `flush-map-three-rewrite-overlap` on the candidate. A discard
and three writes touch four leaves across the 64 GiB boundary; a third
branch keeps its exact data. `flush-map-three-rewrite-wide` adds a fifth
dirty leaf and was the guarded control before prefix accounting. Run
`flush-map-three-rewrite-plain` without instrumentation to check recovery.

With the same gate, use `flush-map-three-rewrite-prefix-serial` and
`flush-map-three-rewrite-prefix-overlap` for five leaves whose ancestor
prefixes fit the nine-node budget. `flush-map-three-rewrite-prefix-over-budget`
touches the same number of leaves but needs ten possible map nodes, so
FUSE still waits. Use `flush-map-three-rewrite-prefix-plain` without the gate.

Use `flush-map-level-three` with `flush-map-four-rewrite-serial` on the
three-level-only baseline and `flush-map-four-rewrite-overlap` on the
candidate. A sparse committed map crosses the 16 TiB boundary and the
edited paths fit nine nodes. `flush-map-four-rewrite-over-budget` moves
one of the same four leaf edits to another prefix, making ten possible
nodes. FUSE must wait there. Use `flush-map-four-rewrite-plain` without
instrumentation to check recovery.

With `flush-map-level-three`, use `flush-map-four-first-serial` on the
baseline and `flush-map-four-first-overlap` on the candidate. The same
four-level layout now starts empty. `flush-map-four-first-over-budget`
requires ten map nodes instead of nine and must still wait. Run
`flush-map-four-first-plain` without the gate to check exact writes and holes.

For `plan-serial`, `plan-overlap`, and `plan-fresh`, run `instrument.py
SOURCE plan` before building. The gate holds the private leaf scan during
a positioned overwrite of an already staged range. FUSE sync waits on the
baseline and completes on the candidate. `plan-fresh` was the guarded
control before committed fresh-leaf planning was detached.
`plan-plain` repeats the overwrite without instrumentation. The fixture
checks the overwrite and zeroes before block flush and after reopen.

With `instrument.py SOURCE plan`, use `plan-empty-serial` on the baseline
and `plan-empty-overlap` on the candidate. A bounded first write has no
committed volume map to authenticate, so FUSE can sync during planning.
Run `plan-empty-plain` without the gate to check the write and holes on reopen.

With the same gate, use `plan-committed-serial` and `plan-committed-overlap`
for the first edit to one committed leaf. `plan-cross-clean` still waits
on the single-leaf-only candidate. `plan-committed-plain` checks
the retained prefix, exact update, and holes on reopen.

`plan-committed-leaf-serial` and `plan-committed-leaf-overlap` hold the
committed span leaf's physical read, with no source instrumentation.
For the same edit against a two-level map, use
`plan-committed-leaf-deep-serial` on the baseline and
`plan-committed-leaf-deep-overlap` on the candidate. The fixture checks the
exact write and surrounding holes after reopen.

For a 256 KiB edit across two fresh leaves, use
`plan-wide-committed-leaf-serial` and `plan-wide-committed-leaf-overlap`.
The gate holds the second leaf's physical read. For a pair that shares one
branch in a two-level map, use `plan-wide-committed-leaf-deep-serial` on the
baseline and `plan-wide-committed-leaf-deep-overlap` on the candidate. For a
pair that crosses a branch boundary, use
`plan-wide-committed-leaf-cross-branch-serial` on the baseline and
`plan-wide-committed-leaf-cross-branch-overlap` on the candidate. No source
instrumentation is needed.

Add `--mirror` to both cross-branch runs to compare the mounted mirror
path. On the candidate, repeat with `--short-peer-map` to verify guarded
recapture after a short read of the second leaf on its peer. FUSE must
sync while the write is still held; export and reopen verify the write,
the neighboring blocks, and the FUSE file. The
`plan-committed-leaf-deep-overlap --mirror` mode covers one committed leaf.

To count guarded root reads, run `plan-wide-committed-leaf-overlap` and
`plan-wide-committed-leaf-five-level-shared-overlap` with `--mirror
--short-peer-map --guarded-root-reads 2` on the baseline and change the
expected count to `1` on the candidate. The fixture counts the exact
committed root on either member from the injected fault to WRITE
completion, before the actor starts readback or FLUSH.

For a three-level map, `plan-wide-committed-leaf-cross-outer-serial` and
`plan-wide-committed-leaf-cross-outer-overlap` hold the second leaf of a
256 KiB edit across the 64 GiB boundary.

For a four-level map, `plan-wide-committed-leaf-cross-deep-serial` and
`plan-wide-committed-leaf-cross-deep-overlap` hold the second leaf of a
256 KiB edit across the 16 TiB boundary.

For a five-level map, `plan-wide-committed-leaf-five-level-shared-serial`
and `plan-wide-committed-leaf-five-level-shared-overlap` hold the second
leaf of a 256 KiB edit whose paths share two interior nodes. The same size
edit across 16 TiB (`plan-wide-committed-leaf-five-level-over-budget-serial`)
would require ten objects and still waits.

For a six-level map, `plan-wide-committed-leaf-six-level-shared-serial`
and `plan-wide-committed-leaf-six-level-shared-overlap` hold the second leaf
of a 256 KiB edit across 256 MiB. The two paths share four interior nodes.
The same-size edit across 64 GiB requires ten objects. Run
`plan-wide-committed-leaf-six-level-over-budget-serial` on the nine-object
baseline, and `plan-wide-committed-leaf-six-level-outer-overlap` on the
ten-object candidate. `plan-wide-committed-leaf-six-level-deep-serial`
crosses 16 TiB and waits on the ten-object build. Use the corresponding
`-deep-overlap` mode on the eleven-object build. Use `-top-serial` and
`-deepest-serial` on that build for the 4 PiB and 1 EiB splits. On the
shared-walk build, use `-top-overlap` and `-deepest-overlap`: FUSE must
sync while the second leaf read is held. All rows check FUSE and ublk
bytes after reopen.

With the same gate, use `plan-cross-serial` on the baseline and
`plan-cross-overlap` on the candidate. A 64 KiB overwrite crosses a leaf
boundary with pending writes on both sides. `plan-cross-plain` checks the
two-dirty-leaf case without instrumentation.

Use `plan-cross-fresh` on the baseline and `plan-cross-fresh-overlap` on the
candidate with only the first leaf dirty. The gate holds the dirty leaf
scan; the fresh leaf's authentication still runs under the Pool lock.
`plan-cross-clean` keeps both maps fresh and was the guarded control on
the single-leaf-only candidate.
`plan-cross-fresh-plain` checks the mixed case without instrumentation.

Use `plan-wide-serial` and `plan-wide-overlap` with `instrument.py SOURCE
plan-wide` to hold private-map planning for one 256 KiB cross-leaf write.
Only the first leaf is dirty. `plan-wide-oversized` (260 KiB) still holds
the Pool lock during the scan. Use `plan-wide-plain`
without instrumentation to check the full range after reopen.

With `plan-wide`, use `plan-wide-committed-serial` on the single-leaf-only
baseline and `plan-wide-committed-overlap` on the candidate. Both leaves
start with committed data and no dirty edits. The write spans both leaves
in one 256 KiB request. The 260 KiB control was guarded before the
1 MiB planner. Use `plan-wide-committed-plain` for the uninstrumented
reopen. For the 1 MiB two-leaf write, use `plan-wide-committed-full-serial`
on the baseline and `plan-wide-committed-full-overlap` on the candidate.
Check the one full-range callback, no early block reply, and exact
reopen of the FUSE file, written data and zero blocks, and both neighbors.

Run the same committed 256 KiB pair with `instrument.py SOURCE span-decode`
to hold sparse-span decoding rather than the edit scan. The baseline
decodes under the Pool lock; only the candidate should let FUSE finish
during the hold. `plan-wide-oversized` waited with this gate at the
former 256 KiB preparation limit.

For `plan-discard-serial` and `plan-zeroout-serial` on the baseline, and their
`-overlap` counterparts on the candidate, instrument with `plan-zero`. The
fixture checks that Linux `BLKDISCARD` and `BLKZEROOUT` reach the zero/discard
callback rather than falling back to ordinary writes. FUSE must sync during
the held leaf scan only on the candidate. `plan-discard-fresh` was the guarded
control before fresh-leaf capture. `plan-discard-plain` repeats the dirty case
without instrumentation. Readback and reopen check the cleared range and adjacent data.

The `plan-discard-mixed-*` and `plan-zeroout-mixed-*` cases send one request
across a leaf boundary with only the first leaf dirty. Use `-serial` on the
baseline and `-overlap` on the candidate, both with `plan-zero`. The gate
checks that the callback received the entire cross-leaf range. Run
`plan-discard-mixed-plain` without instrumentation to check the same data
and adjacent blocks after reopen.

With the same gate, use `plan-discard-wide-serial` and
`plan-zeroout-wide-serial` on the baseline, and their `-overlap`
counterparts on the candidate. Each issues one 256 KiB cross-leaf request.
`plan-discard-oversized` was the guarded 260 KiB control at the former
256 KiB preparation limit. `plan-discard-wide-plain` checks the cleared
range and adjacent blocks without instrumentation.

For two fresh leaves with committed spans, use `plan-zero` with
`plan-discard-committed-serial` and `plan-zeroout-committed-serial` on the
baseline and the corresponding `-overlap` cases on the candidate. Each
checks one 256 KiB callback, with committed data and holes in its range.
The corresponding `-plain` cases verify the cleared range and retained
neighbors after reopen. For a 1 MiB request, use `plan-discard-full-serial`
and `plan-zeroout-full-serial` on the baseline, and their `-overlap`
counterparts on the candidate. Each must reach one callback covering
both committed leaves, and the block operation must not reply during
the hold. Check the FUSE file, cleared range, and neighboring bytes
after reopen.

Use a disposable Linux 7.0 or newer guest with FUSE, `ublk_drv`, and no
other ublk devices. Build `tidefsctl` with `--features block-volume`.
Run the fixture as root in a private mount namespace:

```sh
sudo unshare --mount --propagation private \
  python3 validation/mounted-volume-preparation/run.py /path/to/tidefsctl /var/tmp plain
```

The fixture creates one loop member, mounts its filesystem, and attaches a
named volume through that same owner. It stages a direct block write, then
issues block and file `fsync`. After clean export and reopen it checks the
file and volume bytes, including an untouched block and holes on the volume.

For the concurrency check, first run `instrument.py` against a disposable
source copy before building. It inserts a one-shot gate immediately before
the volume payload hash. Use `serial` on the baseline and `overlap` on the
candidate. The candidate must complete the unrelated FUSE `fsync` while the
hash is held, without returning from the block `fsync`. The baseline waits
for release. Run `plain` again with a build without instrumentation.

Use `dual-serial` and `dual-overlap` for two attached named volumes. Pause both
hashes, then check whether FUSE can sync. Release the later volume first and
require its `fsync` to finish while the earlier flush is still held. Reopen
the Pool and check both distinct volume images and the FUSE file.

Use `full-serial` and `full-overlap` for saturation with three attached
volumes. Keep two hashes paused and start the third flush. On the baseline
it reaches the hash under the Pool lock and blocks FUSE. On the candidate,
it must queue without reaching the hash; FUSE must sync while it waits.
Release one slot and verify the queued flush can finish with the first
slot still paused. Check all three volumes and the FUSE file after reopen.

Use `cold-serial` on the baseline and `cold-overlap` on the candidate with
uninstrumented CLI builds. These rows use the member-sync interposer from
`local-read-progress`; the read is 1 MiB at offset 1 MiB in an attached FUSE
filesystem, opened after reopen and before the block flush. The candidate
must return the exact range before releasing the ublk member sync. The
larger `cold-fallback` flush must still make the reader wait. All rows check
the exact file and volume images after a final reopen.

Use `block-read-serial` on the baseline and `block-read-overlap` on the
candidate with uninstrumented builds. The gate holds the member payload
read for a direct, nonzero-offset read within one committed allocation.
FUSE `fsync` must finish before release on the candidate. Both rows verify
the two carriers after reopen.

Run `block-read-disjoint-serial` on the baseline and
`block-read-disjoint-overlap` on the candidate. A pending overwrite starts
immediately after the read, within the same committed allocation. On the
candidate, FUSE `fsync` must finish while the member read is held.
`block-read-dirty` and `block-read-zero` are the baseline for a staged edit
at the start of the read. The candidate modes `block-read-dirty-overlap`
and `block-read-zero-overlap` must let FUSE finish while the committed
payload is held. The read returns the pending data or zero alongside the
verified remainder. `block-read-dirty-plain` checks the leading edit without
the interposer.

Run `block-read-interior` and `block-read-trailing-zero` on the baseline and
the same modes with `-overlap` on the candidate. With one committed allocation
covering the request, FUSE must sync while the read is held only on the
candidate.
`block-read-interior-plain` repeats the interior edit without the interposer.
All rows check the pending bytes before flush and the final volume after reopen.

Run `block-read-two-edits` on the baseline and `block-read-two-edits-overlap`
on the candidate. An overwrite and a zero replace two blocks of one verified
allocation. FUSE must sync while the read is held only on the candidate.
`block-read-two-edits-plain` checks the two edits without the interposer,
before flush and after reopen.

Use `block-read-three-edits` on the baseline and `block-read-three-edits-overlap`
on the candidate. The read combines two overwrites, a tombstone, and one
committed block. `block-read-four-edits` still waits; it reads five blocks
so that one committed block still needs actual member I/O.
`block-read-three-edits-plain` checks the exact bytes without the interposer.

Run `block-read-pair-serial` on the baseline and `block-read-pair-overlap`
on the candidate. A nonzero-offset read spans two adjacent committed
allocations; the gate holds the second payload, which is larger than the
first. FUSE `fsync` must finish before release on the candidate. In
`block-read-pair-gap` on the baseline and `block-read-pair-gap-overlap` on
the candidate, the allocations are separated by a one-block hole.
`block-read-pair-wide-gap` uses two hole blocks and must still wait. Check
both allocations and the exact zero gap in the direct read and after
reopen. `block-read-pair-gap-plain` repeats the one-block case without the
interposer.

Run `block-read-leaves-serial` on the baseline and `block-read-leaves-overlap`
on the candidate. A direct read spans two allocations across a 1 MiB leaf
boundary. Hold the second payload read; FUSE must sync before release only
on the candidate. `block-read-leaves-gap` on the baseline and
`block-read-leaves-gap-overlap` on the candidate leave the first block of
the second leaf unallocated. The one-block gap permits overlap.
`block-read-leaves-plain` and `block-read-leaves-gap-plain` repeat the
adjacent and one-block cases without the interposer. Check exact reads
and reopen for each row.

Use `block-read-leaves-dirty` on the baseline and
`block-read-leaves-dirty-overlap` on the candidate for a pending overwrite
on the right. `block-read-leaves-zero-overlap` tests a tombstone on the
left. `block-read-leaves-dirty-plain` checks the overwrite without the interposer.

Use `block-read-leaves-two-edits` on the baseline and
`block-read-leaves-two-edits-overlap` on the candidate for a left tombstone
and a right overwrite. `block-read-leaves-same-side` still waits when both
edits are on the left. `block-read-leaves-two-edits-plain` checks the same
range without the interposer.

Use `block-read-leaves-gap-edit` on the baseline and
`block-read-leaves-gap-edit-overlap` on the candidate for a pending write
into the one-block gap. Both committed slices must still verify.
`block-read-leaves-gap-edit-plain` checks the same range without the interposer.

For two unallocated blocks, use `block-read-leaves-wide-gap` on the baseline
and `block-read-leaves-wide-gap-overlap` on the candidate. A three-block gap
(`block-read-leaves-three-gap`) still waits. With a pending write to just the
first gap block, `block-read-leaves-wide-gap-edit-overlap` must return it and
the remaining zero block. Repeat that read without the interposer using
`block-read-leaves-wide-gap-edit-plain`.

Run `cold-clean-serial` on the baseline and `cold-clean-overlap` on the
candidate. A block client flushes a volume with no pending edits; the child
must return its exact range while the actual member barrier is held on the
candidate. `cold-clean-error-overlap` injects `EIO` at that barrier; the block
caller must see the error, a fresh flush must succeed, and both carriers must
reopen with the original bytes.

Run `mixed-read-serial` on the baseline and `mixed-read-overlap` on the
candidate. Hold the ublk payload read, then hold a primary writer at its
member sync. A cold read on the child must return the exact 1 MiB range at
offset 1 MiB with both gates held. Neither held operation may reply early.
Check both files and the volume after reopen.

Run `block-read-pending-serial` on the baseline and
`block-read-pending-overlap` on the candidate. Hold the FUSE writer at its
member barrier after staging a block overwrite and a tombstone in the volume.
Only the candidate may return the two pending blocks before barrier release.
`block-read-pending-partial` adds one committed block and must still wait.
`block-read-pending-plain` checks the same two-block read without the gate.

Use the corresponding `block-read-pending-cross-{serial,overlap,partial,plain}`
modes for an overwrite at the end of one leaf and a tombstone at the start
of the next. The partial control includes a committed block in the second leaf.

Run `block-read-mapless-empty-serial` and `block-read-mapless-staged-serial`
on the baseline, and the corresponding `-overlap` modes on the candidate.
Each reads 64 KiB across a leaf boundary during a held FUSE member barrier.
The empty case returns zeros; the staged case returns one block from each
leaf with zeros around them. `block-read-mapless-mapped-serial` commits a
map with data outside the requested range and must still wait. All modes
check exact FUSE and ublk bytes after reopen.

Run `block-read-captured-serial` on the baseline and
`block-read-captured-overlap` on the candidate. Both stage one overwrite
per leaf in a mapped volume, then read 64 KiB across the boundary while
the FUSE member barrier is held. `block-read-captured-partial` leaves one
committed block uncovered and must still wait. Check exact bytes after reopen.

Run the hash-gated fixture with `cross-serial` on the baseline and
`cross-overlap` on the candidate. A 64 KiB write straddles the 1 MiB leaf
boundary; FUSE must sync while block preparation is held on the candidate.
`cross-guarded` adds one 4 KiB block to the same two leaves and must still
wait. All rows check the exact volume data and surrounding holes on reopen.

Use `leaves-serial` on the hash-gated baseline and `leaves-overlap` on the
candidate to check the original four-leaf change. Both stage 64 KiB.
`leaves-guarded` checks five leaves on the four-leaf baseline;
`leaves-five-overlap` checks the same edits on the five-leaf candidate.
`leaves-six-guarded` keeps the same byte count on the five-leaf baseline. Use
`leaves-five-plain` without instrumentation. Reopen checks each edit and
its neighbors.

Run `leaves-eight-serial` on the five-leaf baseline and
`leaves-eight-overlap` on the candidate. Both stage 64 KiB; the candidate
must let FUSE sync during packing. `leaves-eight-fragmented` has 65 committed
spans in its first leaf, and `leaves-nine-guarded` has an extra leaf at the
same byte count: both still wait. Run `leaves-eight-plain` without the gate.

For discard-only flushes, use `instrument.py SOURCE flush-discard` to hold
leaf packing before it copies the committed spans. `flush-discard-serial`
and `flush-discard-overlap` remove 64 committed blocks on the baseline and
candidate, respectively. `flush-discard-oversized` removes 65 blocks and
must still wait. `flush-discard-plain` checks the same 64-block discard
without instrumentation.

Use the same gate with `flush-discard-mixed` on the discard-only baseline
and `flush-discard-mixed-overlap` on the mixed-batch candidate. Both replace
one of the 64 discard markers with a pending write. The
`flush-discard-mixed-payload-over` control replaces 17 markers with data
and must still wait. Run `flush-discard-mixed-plain` without instrumentation.
Check writes, discards, and neighboring bytes before flush and after reopen.

Run `instrument.py SOURCE copy` in a disposable source copy before building
for `copy-serial` (baseline) or `copy-overlap` (candidate). The gate pauses an
ordinary block write just after admission, before it copies into the private
dirty map. The block write must not reply while held. The candidate must let
FUSE sync, then return the exact unflushed block bytes and surrounding holes
before the block client issues `fsync`. Check both carriers after reopen.

Run `instrument.py SOURCE scan` for `scan-serial` (older baseline) or
`scan-overlap` (current 64 KiB path). For `scan-wide-serial` and
`scan-wide-overlap`, use `instrument.py SOURCE scan-wide`. The gate stops
zero detection in one 256 KiB write that clears a committed block, leaves
holes, and writes new data, including its last block. FUSE sync waits on
the baseline and on the 260 KiB `scan-oversized` control. Check exact
bytes before block `fsync` and after reopen. `scan-wide-plain` uses an
uninstrumented build.

This does not qualify larger reads or maps, standalone or clustered exports,
or physical power loss.
