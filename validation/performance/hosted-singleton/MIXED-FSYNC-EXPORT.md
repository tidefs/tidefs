# File sync and export in the mixed singleton workload

File `fsync` accounted for 613 ms of the 673 ms median TideFS batch
before export. Export alone cannot close the gap: TideFS took 816 ms
including export, versus 158 ms for OpenZFS. All six clean read-only
reopens verified the expected bytes.

## Workload

Build the release `tidefsctl` at `tidefs/tidefs@a50621d2b` with
`cargo build --release --locked --offline -p tidefsctl --bin tidefsctl`.
Use the same Linux guest (`7.0.0-44-generic`) and fresh 512 MiB sparse
files on ext4 for both single-member Pools. The guest ran OpenZFS
userland `2.2.2-0ubuntu9.5` and module `2.4.1-1ubuntu5.1`. Both arms
used checksums, no atime updates, and explicit file sync. OpenZFS used
`ashift=12`, `checksum=sha256`, `recordsize=128K`, `sync=standard`,
and compression and dedup off. TideFS used its default file-device
settings and signed roots. The fixture generated deterministic
incompressible data. Host caches were not dropped.

Seed an 8 MiB read file and a separate 4 KiB write target, sync them,
export, then import writable. On one client, repeat 64 times: read the
next 128 KiB, overwrite the 4 KiB file at offset zero, then call
`fsync` on that file. Time each call separately and retain the combined
write-plus-`fsync` latency. Time export through mount disappearance
and TideFS owner exit. Verify the SHA-256 of all 8 MiB and the exact
final overwrite after a new read-only import. Setup, exact-byte checks
and import time are outside the timed batch. Start the three alternating
pairs with OpenZFS, TideFS, and OpenZFS respectively.

## Results

| Trial | Backend | Ops/s | Read p95 (ms) | Write total (ms) | `fsync` total (ms) | Write + `fsync` p95 (ms) | Export (ms) | Batch + export (ms) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | OpenZFS | 981.56 | 0.452 | 1.47 | 119.44 | 2.052 | 34.56 | 164.96 |
| 1 | TideFS FUSE | 188.10 | 0.152 | 55.62 | 615.84 | 12.119 | 135.81 | 816.28 |
| 2 | TideFS FUSE | 193.48 | 0.118 | 54.35 | 600.30 | 11.855 | 108.23 | 769.81 |
| 2 | OpenZFS | 1041.05 | 0.343 | 1.32 | 113.24 | 1.978 | 34.06 | 157.01 |
| 3 | OpenZFS | 1034.63 | 0.271 | 1.35 | 113.94 | 2.047 | 33.81 | 157.52 |
| 3 | TideFS FUSE | 190.23 | 0.097 | 53.03 | 613.14 | 11.950 | 144.28 | 817.15 |
| | **OpenZFS median** | **1034.63** | **0.343** | **1.35** | **113.94** | **2.047** | **34.06** | **157.52** |
| | **TideFS median** | **190.23** | **0.118** | **54.35** | **613.14** | **11.950** | **135.81** | **816.28** |

TideFS reached 18.4% of OpenZFS operations/s, at 5.84× the combined
write p95. OpenZFS's largest operations/s deviation from its median
was 5.13%; the result misses the target even allowing the full 5% noise
budget. The older `acb41b073` comparison used the same medium type but
did not control host conditions across runs. Its absolute timings do
not establish a speedup for either backend.

In a separate TideFS run, `strace -ff -qq -yy -ttt -T` counted successful
calls against the exact member path. The timed batch issued 31,356
`pread64`, 321 `pwrite64`, 257 `fdatasync`, and one `fsync`. Of the
reads, 19,599 were 493 bytes. The interval from the end of the batch
through export completion added 2,919 member reads and 18 member syncs.
Tracing changed absolute latency and did not identify the callers, so
these are counts for diagnosis, not timing attribution to code paths.

## Attribute the small reads

Run the release CLI at `tidefs/tidefs@b3b915ae4` on the same ext4-backed
guest. Seed a third file with 0, 32, or 128 distinct 128 KiB blocks
before the measured writable import. Keep it unchanged and run eight
of the same read, overwrite, and file-sync pairs. The application marks
entry and exit of each `fsync` using the wall clock. Run `strace -ff -k
-ttt -T -yy -s 0 -P MEMBER` on the writable remount owner; count calls
against the exact member inside those eight intervals. Classify queue
reads by the `reclaim_persistence::pending_queue` frame, not record size.
All three read-only reopens verified the full payload, the final
overwrite, and every byte of the guard file. These are counts, not
latency comparisons: stack tracing perturbs the run.

| Unchanged guard | All member reads in eight `fsync`s | Reclaim-queue reads | Queue reads, first → eighth `fsync` | Member `fdatasync` / `fsync` |
| ---: | ---: | ---: | ---: | ---: |
| 0 MiB | 1343 | 909 | 48 → 178 | 33 / 1 |
| 4 MiB | 1349 | 915 | 48 → 172 | 33 / 1 |
| 16 MiB | 1307 | 873 | 48 → 166 | 33 / 1 |

Queue reads include index and page loads and their receipt checks. In the
zero-guard run, 602 of the 742 reads of 493 bytes came from this path.
The other publication calls accounted for 240 reads in each run, outside
the queue classifier. The increasing work in this fixture follows the
queue accumulated across overwrites, not the added unchanged file data.
The publishing path serializes the queue and strictly reads its selected
pages before replacing the index. Adding read workers cannot remove
that work or bound its growth.

## Native FUSE control at a held reclaim page

Run the release CLI at `tidefs/tidefs@a83eff1c0` on one disposable
512 MiB Linux file-backed member on tmpfs. Mount `noatime`. Seed an
unchanged 1 MiB file and sync twelve overwrites on another inode.
Export and mount writable again before the measured overwrite. Open
the unchanged file read-only with `O_DIRECT` and verify a 256 KiB
read before arming the hold.

A private preload fixture matches the exact member descriptor and a
return address in `reclaim_persistence::read_page`. It holds the first
matching `pread` before the syscall. After the hold marker, issue a
256 KiB aligned read at a different offset of the unchanged file on
the same mount. Wait 500 ms, then release the member read.

| Trial | Held member offset | Bytes in held call | Read replied before release | After release | Cold reopen |
| ---: | ---: | ---: | --- | --- | --- |
| 1 | 1,573,780 | 493 | No | Sync succeeded; read exact | Read-only and writable exact |
| 2 | 1,572,905 | 493 | No | Sync succeeded; read exact | Read-only and writable exact |

The sync was still pending at release in both runs. The reopen checks
cover the final 4 KiB overwrite and the whole unchanged file after
clean export. This is a progress control with injected delay, not a
latency measurement or a crash-recovery result. Run log SHA-256:
`61ead2a32373b9a35f3adcebf471f06e410a5fb8d9e38f21aa78b11a345f095d`.

## Private mounted reclaim check

The Linux fixture combines the native FUSE receive loop, the detached
reclaim worker, and the existing direct open-file read view on a
disposable 64 MiB singleton. A preload shim holds one real `pread` at the
selected reclaim-page offset on that member. Under the hold, a read on
the same mount returned exactly 256 KiB from the independent open view.
The selector and member write count were unchanged and the `fsync` reply
was still pending. Before releasing the hold, the test flips one payload
byte on the member. The worker reports a checksum mismatch and the
mount replies `EIO`, leaving the predecessor and live queue unchanged.

The fixture accepts a 4 KiB overwrite through the mount. `fsync` drains
the write buffer and calls the mounted commit preparation and combined
checkpoint builder. The builder returns the actual signed successor and
candidate queue before checking the selected reclaim pages. During the
hold, metadata remains dirty and the staged claim stays charged. After
`EIO`, both remain pending. The test restores the damaged byte and
retries `fsync`. With the page read held again, it signals the client
thread and waits for the owner to observe the kernel's `FUSE_INTERRUPT`.
The request remains pending and a new open is refused until collection.
On release the owner returns `EINTR` without selecting. A final `fsync`
on the same descriptor, without another write, selects and completes
the scoped barrier. Both cold reopen modes verify the signed root,
exact overwrite, independent file, and reclaim queue.

### Retry a parked checkpoint that folded a durable intent

A separate trial records a durable data intent on another inode before
issuing the mounted `fsync`. The owner folds the intent into its candidate
before parking. After the worker detects the damaged reclaim page, the
selector and live queue remain unchanged. The owner restores the prior
inode version and bytes and keeps the original durable intent. Another
`fsync` on the same descriptor selects both writes and retires the intent.
Both writable and read-only reopen verify the file bytes and exact queue.
The intent case passed twice (tidefs/tidefs@10cff5a9d).

### Discard provisional inode cache entries on rollback

The negative control cached the provisional replayed inode through an
owner path read. After the checksum failure, the state held the restored
inode version but another path read still returned the replayed bytes.
The commit attempt now evicts the affected inode cache entries when it
restores that state, as it already does when it installs a selected root.

The mounted test primes the cache again before a separate kernel
interrupt. After both `EIO` and `EINTR`, the next owner read returns the
restored bytes and the on-disk intent remains. Retrying `fsync` selects
both writes, retires the intent, and returns exact bytes on both cold
reopens. The test passed twice.

The fixture does not expose a provisional inode through FUSE. Adapter
cache visibility, dirty-range cleanup, and untraced performance need
separate checks. Production dispatch stays synchronous.

### Hold Pool custody until the owner collects

The mount uses an owned Pool import and one bounded preparation lane.
After the kernel interrupt, the exact import record refuses a separate
exclusive lock while the read runs and again after the result is ready
but uncollected. Both the import-record lock and the worker credit become
available after collection. Offline export and re-import still refuse
while the mount owns the Pool. After the retry and unmount, the owner
exports and removes the import record. Fresh writable and read-only
imports verify the selected root, file bytes, and exact reclaim queue.
The two mounted tests cover this sequence with and without intent replay.

### Refuse alias truncation and defer kernel cleanup

The private mount negotiates atomic truncating open. While the cancelled
sync still owns the held page read, `open(O_TRUNC)` through its hard-link
alias reaches the owner and returns `EBUSY`. The kernel sends `FLUSH`
when a separate alias handle closes, `RELEASE` when an independent
mapping drops its last file reference, and `FORGET` when a lookup-only
entry is invalidated. The fixture retains those requests and applies
them in arrival order only after collection. The close remains pending
until then. Both cold imports verify the overwrite through both names.
The private receive loop stops at three retained cleanup frames; a
batched forget uses one slot and records every lookup count. An extra
close waits in the kernel, then completes after the owner collects the
result and drains the queue. At capacity, the owner cannot observe a
kernel interrupt, so it discards the read result after collection and
returns `EAGAIN` without selecting. The test signals the client only
after the queue fills, verifies the interrupt was not observed, and
retries the pending write. An interrupt observed before capacity still
returns `EINTR`. The shutdown test stops receiving without waiting for a
kernel request, joins the worker, refuses the parked sync with `EINTR`,
and drains the accepted cleanup. During the join the import lock and
worker slot remain held. After export a read-only import selects the
same predecessor and returns the original bytes through both names.
These are private fixture checks, not production admission or shutdown.

When completion and kernel input are both ready and the cleanup queue has
room, the fixture receives at most one frame before collecting. In three
runs the client was signalled after the healthy read result was ready;
the kernel interrupt was readable before collection and `fsync` returned
`EINTR` without changing the selected root. The worker slot and import
claim stayed held until collection. The same descriptor retried and both
cold imports verified the overwrite. Saturation still returns `EAGAIN`
when intake cannot observe an interrupt.

Run only in a disposable private Linux mount namespace with `/dev/fuse`
and Python 3 for the mapping helper:

```sh
scratch=$(mktemp -d)
cc -O2 -Wall -Wextra -Werror -fPIC -shared \
  validation/performance/hosted-singleton/hold-reclaim-page.c \
  -o "$scratch/hold-reclaim-page.so" -ldl
export TIDEFS_TEST_RECLAIM_HOLD="$(mktemp -d "$scratch/pool.XXXXXX")"
LD_PRELOAD="$scratch/hold-reclaim-page.so" \
  cargo test --release --locked -p tidefs-local-filesystem --lib \
  mounted_checked_reclaim_page_allows_an_exact_open_view \
  -- --ignored --nocapture --test-threads=1
```

Mounted damage, interruption, and retry run log SHA-256:
`f2b9c694910f6b14832b4a6b64097e64448333db98784d9a477211093bd9048e`.

Integrated mounted custody and replay-cache run log SHA-256:
`636ec941b9be059d0e26bed2301f44754c181ea563a08976a745f2110adb6252`.

Integrated alias truncation and deferred cleanup run log SHA-256:
`1dfec43528de32af38db755bfa9ce6e7166b98a183f5b7a15e804c2e63193dfe`.

Integrated queue limit and shutdown run log SHA-256:
`7aefe336c0b005e759932085141890e6769cabf49e091db3267ccec1df1b73ff`.

Receive saturation, ordinary interrupt, and shutdown run log SHA-256:
`ee8466be598adbe68532e45bfe30f6e6b8d8b3112fcf3f0d9bf252395f785066`.
To run the shutdown case, use
`mounted_reclaim_shutdown_drains_before_releasing_custody` and a fresh
empty scratch directory.

Ready completion and interrupt run log SHA-256:
`e2a428b86db2ff10681981f3b1a5c47c78a96ccc40936a477bc0319ebc6a730e`.
To run that case, use `mounted_reclaim_observes_ready_interrupt_before_selection`
and a fresh empty scratch directory.

Exact reclaim read credit and one-byte-short run log SHA-256:
`7d219bd9fad74d223441f499a6d3dc033c4f147062cd198d2ce7875c12b8bd88`.
Run `mounted_reclaim_credit_exact_fit_and_one_byte_short` and
`mounted_reclaim_credit_exact_fit_with_retained_snapshot` in separate
empty scratch directories. In both cases the one-page fixture needed six
reads and 2,504 bytes for the index, page, and their receipts. One byte
less read only the index and returned `EAGAIN`, keeping the dirty write,
selected root, and append frontier unchanged. No worker slot or member
custody was acquired for that attempt. At exact credit the same
descriptor completed; fresh read-only and writable imports verified the
overwrite and, when retained, the snapshot's original contents. This is
not a bound on ordinary mounted queue size or retirement work.

Two-page cancellation run log SHA-256:
`79c4098f978ded49cdae469be4f9a79914624a95ee16a089871fc52f0fe74b05`.
In three runs of `mounted_checked_reclaim_page_discards_provisional_inode_cache`,
the kernel interrupt arrived while the first page body read was held.
After release, the worker completed only that body and its receipt reread;
it issued no read for the second page. The import claim and worker slot
remained held until collection. Same-descriptor retry and both cold
imports passed. This stops further submissions, not an in-flight syscall.

#### Inline read delays collection

Run `mounted_reclaim_inline_read_delays_ready_sync` with the same shim
and a fresh scratch directory. The test holds the selected reclaim page
and a disjoint direct read at its manifest on the same mount. It releases
the reclaim page first and waits for the worker to deliver its result.
The selected root, pending `fsync` reply, worker slot, and import claim
remain unchanged while the read is held. When the read is released, it
returns exact data and the sync completes. Fresh read-only and writable
imports verify the overwrite. The focused case passed three times, and
the six other private mounted cases passed. This test does not change
production dispatch. Linux run log SHA-256:
`60f4e5f4a92a791e4de0b082c8eff17e0609a4e22ca58064a1f88249e79abd76`.

#### Collect while a worker holds the read

Run `mounted_reclaim_collects_while_deferred_read_is_held` with the same
two holds. Reclaim and the read share a two-slot worker budget; a second
read returns `EAGAIN`. After releasing the reclaim page, the receiver
collects the result and returns `EAGAIN` for `fsync` while the first read
is still held. The private gate refuses before attempting publication:
the root and append frontier stay unchanged, the overwrite remains
dirty, and the read retains its slot and import claim. Releasing the
read returns exact data. Sync on the same descriptor then succeeds, and
both cold imports verify the overwrite. Three focused runs, seven
other private mounted cases, and nine reclaim-persistence tests passed.
This does not test publication with a live read pin or change production
dispatch. Linux run log SHA-256:
`962f8d33bdaa6ba7c0e3499be23d36653bd9c6b69aec0d0e872b0050b1ec9b60`.

#### Select with a disjoint read pin

Run `mounted_reclaim_selects_with_a_disjoint_read_pin` with the same two
holds. This case lets the ordinary publisher run instead of applying the
fixture's conservative refusal. `fsync` returned success before the read
was released. The new root was selected and the append frontier moved
while the read still held its pin; all manifest and chunk payload/receipt
identities for that file stayed unchanged. The read then returned exact
bytes, and both cold imports verified the acknowledged overwrite. Three
focused runs, eight other mounted cases, and nine reclaim-persistence
tests passed. The fixture did not force span reuse, and this result does
not promote the private dispatch path. Linux run log SHA-256:
`2c7bae4bea2a9ac12b037b5d811c72cc4c0a872f36edf03fccdecfd273d10edc`.

#### Decline the shared publisher without serial fallback

On `experiment/parked-shared-only` (`tidefs/tidefs@818311085`), run
`mounted_reclaim_declines_serial_fallback_with_a_disjoint_read_pin` with
the same two holds. A nonzero low watermark makes the shared publisher
ineligible without exhausting the member. While the read is held, `fsync`
returns `EAGAIN` with no change to the write count, append frontier,
selected root, or pinned file's payload and receipt identities. After
drain, the same descriptor succeeds with the watermark still set. Both
cold imports verify exact data. Three refusal runs, two eligible live-pin
runs, eight other mounted cases, and nine reclaim-persistence tests
passed. This isolates a shared-publisher refusal, not span exhaustion.
Linux run log SHA-256:
`db165e0e2bf8de9836540831c88c48791a5317d6b78ecf4a82a24492e1154c63`.

#### Trace post-selection writes with a live read pin

With the same shim and a fresh scratch directory per run, use
`mounted_reclaim_traces_live_pin_sync_tail` for the unchanged table and
`mounted_reclaim_traces_live_pin_sync_tail_with_changed_quota` for the
changed table. The latter changes the legacy quota table in the fixture
without publishing it before the tested `fsync`. The tests check whether
the append frontier advances after selection. The shim records matching
`member.img` libc calls in `$TIDEFS_TEST_RECLAIM_HOLD/tail-io`, split by
the `tail-begin`, `barrier-begin`, and `barrier-end` markers. An absent
log with all three markers present means no calls matched.

| Legacy quota table | Commit tail | Final barrier |
| --- | --- | --- |
| Unchanged | None | None |
| Changed | 3 `pwrite64`, 3 `fdatasync`, 1 `fsync` | 2 `pwrite64`, 2 `fdatasync`, 1 `fsync` |

Each result repeated three times on Linux from `tidefs/tidefs@748072f0e`
with the test and shim applied. `fsync` returned before the read was
released. The read returned exact bytes, and cold read-only and writable
imports verified the overwrite and the changed quota. Nine other mounted
cases and nine reclaim-persistence tests passed. The counts cover libc
calls to this member, not direct syscalls or drive flushes. The fixture
does not force span reuse or test a crash between selection and the tail.
Linux run log SHA-256:
`89d29322bbe5f7382c48c1dfa3606f7980076be35c64bcca9bee514cd114a1be`.

#### Recover after owner exit before the quota tail

Run `mounted_reclaim_recovers_selected_file_before_quota_tail` as root in
a private Linux mount namespace with the same shim and a fresh scratch
directory. The child process selects and reads back the new filesystem
root while the disjoint read is pinned, then exits without running the
commit tail, replying to `fsync`, or exporting. The parent disconnects
only that fixture's FUSE connection and reaps the child before opening
the member. In three runs, fresh read-only and writable imports found
the exact selected root, overwrite, and alias, but the quota remained
at the predecessor's 16 MiB rather than the unpublished 8 MiB. The
normal changed-quota control recovered 8 MiB after a successful `fsync`.
The focused suite also passed the deferred-read, interrupt, and shutdown
controls and nine reclaim-persistence tests. This was process exit with
the host still running, not a power cut. Linux run log SHA-256:
`b584cd44adc790056bb3c87c3a8578aa80e7379a7247c5c446263f47f8bf573b`.

#### Other private cases

On the experiment branch, use the same command with
`mounted_checked_reclaim_page_replays_a_retained_intent_on_retry` and
an empty scratch directory. The intent run log SHA-256 is
`0252790e47a17751a371797970874282a49e70d15ed19beeabefc32b5fd8c4fb`.

For the inode cache regression, use
`mounted_checked_reclaim_page_discards_provisional_inode_cache` and a
fresh empty scratch directory.

| Run | SHA-256 |
| --- | --- |
| Stale-cache negative control | `7b7872ecb4238f08cf2e5ca4ff7ad9c9244eb6a17604ef26742e2445b8423512` |
| Mounted cache regression and controls | `a2d5329514c07e9f4deb1a3263fe927b552ec9f0a5f88b4a2a299e929883383e` |

## Next design check

Current queue replacement refuses missing or damaged predecessor pages,
including pages the replacement would drop. An [earlier mounted fault
test](../../../docs/PRODUCT_BACKLOG.md#reclaim-page-damage-trial) found
that skipping untouched pages moved a failure from `fsync` to import.
Keep the [foreground damage check](../../../docs/design/foreground-storage-redesign.md#preserve-file-sync-damage-refusal).
Bound the selected base and the new debt together, and test checking
those same pages off the owner for one selecting publication. The drain
must still verify current reachability and exact births before returning
any address to allocation.

At a hard bound on retained debt, finish a funded drain or refuse new
work before consuming protected space. An unbounded delta chain merely
moves the scan to reopen, and repeated full validation still makes file
sync pay for history. Test the same eight calls after short and long
histories, with a retained snapshot, a damaged selected base page, and
cuts before selection and during drain. Require bounded foreground work
and bounded recovery, exact cold reopens, and no skipped debt. Then
repeat the matched Linux workload with the same durability boundary.
This evidence does not qualify online rebake, offline command downtime,
xfstests, or power-loss recovery.

| Input | SHA-256 |
| --- | --- |
| Release CLI | `ab7917df336724c4fb6f5afeceb0017f33d934b0548b4e43ae8e4ce455bef4bc` |
| Timing fixture | `f432f1c6c6e95082ce4a90f71fd4d5f9d07e887e2fa5c81ebb1fe6e23c5625b1` |
| Timing log | `ee68eab6e22654c4e1f5597e75825f96f4a6c5b54f897ca735368052fbb0f00a` |
| Traced fixture | `e477cbc2da76af373f95989643f3594111bfb6773679b0f232f9f849931a0436` |
| Traced log | `1299e17769481a075d8992dfe27d5272272cb68fdcbafe5372c14cbbc684db23` |
| Stack-trace CLI | `99e87d07b0a268aab1b1b7daa1c7fb144489928f82fcb116f228bdfd0bb22c9a` |
| Stack-trace fixture | `77b7a64b28fbcfb69640f84ef6abcfad5ae1d9980f03b73412114a1805ffca73` |
| 0 MiB guard trace | `aec65135c617a0f81f9c05afcfb73258ec4e4f0335bc907bcfc38ea19f4760fb` |
| 4 MiB guard trace | `380de1c21acaf3c30571896649994b04daafd75f60e662c62c0ee89f058c52a7` |
| 16 MiB guard trace | `91713c727ebd34dfb9e424ed5725dccb08ddce6e499c6e35e0c7d51907ebe716` |

## Measure retirement turns under overwrite load

Can the existing idle drain keep the selected queue within the 32-page
allowance used in the mounted read-ticket trial? It did not on a 256 MiB
file-backed singleton. With 600 ms between otherwise identical writes,
the drain retired rows during the workload, but the index still reached
146 pages. A timed pause gives the ordinary scheduler a chance to run;
it does not reserve progress.

Each Linux run used one ordinary strict FUSE mount with `noatime` and
64 KiB chunks. The client repeatedly overwrote and synchronized one
128 KiB file. A trace recorded the predecessor index width each time the
queue encoder checked it, as well as idle and file-boundary drain turns.
The width includes checks issued by retirement as well as file sync.
The queue-row count and page count are different: one page can hold
several rows. Retired rows do not establish physical space reuse.

| Overwrites | Pause between writes | Peak pages during writes | Idle rows retired during writes | Quiet tail | Last live rows sampled in tail |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 48 | None | 193 | 0 | 6 s | 245 |
| 48 | 600 ms | 146 | 138 | 6 s | 245 |
| 192 | None | 253 | 0 | 12 s | 965 |

The traced file-boundary checkpoint path retired no rows in these runs;
the trace does not attribute every commit-time retirement path. After
killing the owner with the file still open, both read-only and writable
imports returned the exact last overwrite and guard. Separate 48- and
192-write cuts without the quiet tail recovered the same bytes. This
compares drain opportunities, not application throughput or power-loss
recovery. No scheduling or on-disk change landed.

| Input | Revision or SHA-256 |
| --- | --- |
| Runtime source | `3f03ce5fe563b07678c79f1d70e7c215d4a2d3c1` |
| Trace source | `bd347a1a6dcd42a6ae1646677845a03ae2d67ebf` |
| Runner on `validate/reclaim-drain-bound` | `fbd831df893b2db1fe86b6b7ec48823cc78975c1` |
| Release CLI | `ec9a792d842b1729ecd6732b3254869dc1b5ad3c28614da5136936b1592446ea` |
| Drain opportunities log | `20965f542d0d03e8e6e7c5e085b0182c08ffa8f43712d61b62faa2b523e2b01f` |
| No-tail cuts log | `4af5458c16c8a3aefc19a6f4bd7233a9b796c043e0aa7e8739aa91fe2461c33d` |

## Try one retirement turn before admitting an overwrite

The existing drain could reduce the queue, but it did not keep admitting
writes under a 32-page predecessor limit. In the trial, the ordinary
strict FUSE write path quoted the selected reclaim index length without
reading its body. At 33–64 pages it gave the drain one protected handoff,
including at most eight planning slices. It re-quoted the selected index
and returned `EAGAIN` if it still exceeded 32 pages. This was an ingress
probe for in-place root-dataset overwrites, not a reservation for the
successor or a hard limit on the next selected queue.

The control completed 48 synced 128 KiB writes. The trial completed six
writes in the first comparison, even with eight client retries separated
by 25 ms. In a repeat with diagnostics, one 128 KiB write resumed after a
refusal; the trial then stalled after the seventh write. The 4 KiB case
stalled after six. The diagnostic runs ended with 35 or 40 metadata rows
and no extent rows in the retrying cases. The raw-file checkpoint was
not due at those samples. The ordinary drain skips filesystem metadata;
the raw checkpoint can nominate it, but its append-pressure trigger
had not fired. Retrying the same drain could not remove those rows.

After each refusal the client verified the last acknowledged bytes and
file size. Read-only and writable imports recovered those bytes and an
unrelated guard after killing the owner with the file still open. The
trial did not change `fsync` verification or inject page damage. Keep the
prototype off `master`: pre-write refusal alone does not establish a
usable bound. Test a funded metadata retirement path before append
pressure, including what happens when retained roots or read pins keep
that path from progressing.

| Input | Revision or SHA-256 |
| --- | --- |
| Base source (the same trial binary supplied the disabled control) | `f8623067d3a213e729cafc076840d69689312b0c` |
| Trial source | `977c895f6a2803eb7510117bda0401316eead3bc` |
| Diagnostic source on `experiment/reclaim-ingress-budget` | `2493564d80e15bc1ab1471fd0a9913dd9ea92301` |
| First release CLI | `b144170667760df46a998a26638b4ddb5983fb1f3e1d02f8b9dd7b8d6ecdb115` |
| Diagnostic CLI | `f268b99a6d1eff2a2e19366d5fac0735ba5005da99dd71cf5174a02ff324b926` |
| Matched trial log | `7f0a80eb758e22ac081434648aad6a44da44e9650dd3bfdafbbd415f40ee196c` |
| Diagnostic trial log | `c8c1a88c5c417293a35194f5587e416b730d5a77de5715070c78b65faea25e78` |

## Retire metadata before append pressure

An ordinary singleton can retire metadata without forcing a raw inventory
checkpoint. The trial gave an in-place overwrite one chance to retire up
to 16 exact rows under the current mounted owner when its selected index
exceeded the 32-page allowance. It used the authenticated protection walk,
freshly read the selected queue, and priced the deletion and replacement
queue together. It used the existing Pool publisher and kept the
ordinary `fsync` check. The allowance was a predecessor check, not a
reservation or a limit on the next selected queue.

The 128 KiB control ran in the same binary with the trial disabled. With
the previous extent-only drain, the 48-write workload stalled after six
writes. Early retirement completed all 48. Each successful batch in the
48-write runs removed 16 rows, issued 161–182 counted reads, and consumed
30,159–32,425 bytes of append credit. The batch changed logical retirement
and the selected queue; the measurement does not establish physical reuse.

| Overwrite size | Target writes | Mode | Completed | Write plus `fsync` p95 | Early batches selected |
| ---: | ---: | --- | ---: | ---: | ---: |
| 128 KiB | 48 | Control | 48 | 11.73, 12.03 ms | 0 |
| 128 KiB | 48 | Early | 48 | 20.83, 20.60 ms | 20 each |
| 4 KiB | 48 | Control | 48 | 9.74 ms | 0 |
| 4 KiB | 48 | Early | 48 | 16.88 ms | 18 |
| 128 KiB | 192 | Control | 192 | 45.45 ms | 0 |
| 128 KiB | 192 | Early | 52 | 21.02 ms for completed writes | 22 |
| 128 KiB | 192 | Early, diagnostic repeats | 192 each | 28.19, 28.48 ms | 87, 88 |

The first long trial stopped after nine refusals. Each of those batches
issued zero counted writes and left append credit unchanged. A diagnostic
repeat refused a 66,307-byte plan at the prefix-fit check despite about
248 MiB of member append room. The next client attempt succeeded. The
other repeat did not refuse. This identifies one legal-placement refusal;
it does not identify the cause of the earlier persistent stall. The two
completed diagnostic repeats took 3.34–3.40 s against 3.01 s for the control.

Every refusal preserved the last acknowledged bytes and size. After an
owner kill, both import modes recovered those bytes and an unrelated
guard. The trial did not inject page damage, test power loss, or establish
progress across raw span boundaries. Keep the runtime off `master`.

| Input | Revision or SHA-256 |
| --- | --- |
| Release trial source | `8e7f588b88030f5c332cdba612062c05e0aed108` |
| Diagnostic source on `experiment/early-metadata-retirement` | `b9e7a661d2b29af8a215e5a7f279e094e6be233e` |
| Release CLI | `66c20456eda18b5e28da5d863cdc1efbdb4926b06a5d5c8e5d6e351b97e0b740` |
| Diagnostic CLI | `b86fb261215f42c24f822f4bac56aa8aa30a17ceed8e675635b897b010a8f91f` |
| Matched short runs | `8bd21e9f3344da7d5b1fbaca25b9cfe847fdae92edea10e9f7d59cc699f22884` |
| Reordered and longer comparison | `2b961178acd6aa4eebab2e131db151e8834ec5e239ad25a65936ae2b921d1cf3` |
| Diagnostic repeats | `5880341d34133352719790e0edb061f00f0372e0858f9660ab4c28bf6a6983f6` |
