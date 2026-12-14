# Mounted overwrite arena qualification

Run `run.py` as root on the named disposable Linux host. Pass `--bin-dir`
with the candidate `tidefs-arena-host`, `tidefs-arena-seed` and
`tidefs-arena-mount` binaries, and `--disposable-host` with the exact guest
hostname. The test compiles a small `cut.c` interposer with the guest C compiler. The runner creates fresh regular files, locks, sockets and
mountpoints under one temporary directory. It does not import an existing Pool.

The fixture mounts two Pool owner processes through the native FUSE session.
Both use one host READ service and one host WRITE service. It stops WRITE,
waits for the first owner to hold a pending worker socket, and checks that
reads on both mounts still return the expected bytes. The fixed-capacity
sequence uses page-aligned buffers and whole, aligned 128 KiB overwrites.
It checks the selected bytes after remount and the two seed grains that the
retained view protects. Each reallocation of either free grain must carry a
strictly newer birth.

The crash cases kill the mounted owner after an acknowledged sync, while
WRITE still holds a queued request, after the witness barrier, and after the
first normal selector write. The runner checks the actual selector copies
before the last two kills. It damages the winning root while its predecessor
is still present and requires mount refusal without a selector update. Other
cases damage a payload outside the requested slice, the retirement index,
and an inherited namespace frame. These are Linux process cuts on regular
files; the guest kernel and its page cache survive. They do not model power
loss or a device dropping writes.

The progress cases first hold one WRITE worker before its data syscall. An
overwrite on a disjoint file on the same mount reaches selection. The second
case holds the single Pool publisher at the witness barrier, observes the
other file's bytes on a distinct, unselected grain, and confirms that a
second Pool can still complete an overwrite. The first file's `fsync`
remains pending and its read does not return the predecessor. No separate
foreground executor is attached to either mount.

This path stages an overwrite on WRITE and replies only after selection.
It does not qualify buffered writeback, arbitrary writes, snapshot mutation,
block-device provisioning, dispatch during a standalone metadata verification
`fsync`, or the matched OpenZFS gate. Its `tidefsd <poolname>` argument is supplied by the test
launcher. It does not install or supervise the services or add a new default
import path.

Run the same fixture with `--write-contract` to inspect WRITE, FSYNC,
FLUSH and RELEASE at `/dev/fuse` without changing the owner binary. The
five cases distinguish ordinary writes, `O_DSYNC`, `O_SYNC`, `RWF_DSYNC`
and `RWF_SYNC`. Each case duplicates the handle and tests both closes.
This mode records the request contract. It does not enable early replies
or prove a different durability contract.

On `experiment/arena-live-write`, run with `--live-write` to hold the
publisher before it writes the witness. The owner exposes the ordinary
WRITE through another open handle but holds synchronous WRITE, explicit
sync and dirty close until publication. The fixture injects `EIO` into a
witness write, checks both waiters, and checks exact bytes after fresh
import. Only the private arena launcher accepts `TIDEFS_ARENA_QA_LIVE_WRITE=1`.
The default arm still replies to WRITE after publication.

Use `--full-rows BASELINE_MOUNT` to test an arena reopened at its hard
retirement limit. Build `BASELINE_MOUNT` from `283b2ef6f`, before the
row-pressure fold. The fixture fills the member through real mounted
writes, verifies the baseline refuses the next write, and then mounts
the same member with the candidate. Use the enlarged QA seeder from
`e72ba8a24` or later. Do not use any existing Pool member for this test.

Use `--wide-wire` to check Linux request sizing on a two-grain `alpha`
seed. The probe compares the default `max_write` with 256 KiB selected
by `TIDEFS_ARENA_QA_PROBE_WIDE_WRITE=1`. The probe does not enable
256 KiB placement. A wide FUSE WRITE must return `EOPNOTSUPP` and leave
both grains and the selected generation unchanged.

On `experiment/arena-wide-commit`, use `--wide-commit` to test the
opt-in two-grain write and recovery path. The private launcher enables
it with `TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE=1`; the wire probe on its own
still rejects wide writes. Use the `--wide-alpha` seeder fixture and a
host WRITE service with two slots per Pool. `compare.py --compare-wide`
compares the same 256 KiB application write and `fsync` against narrow
FUSE fragmentation and OpenZFS. It uses one client per Pool.

On `experiment/arena-wide-admission`, use `--mixed-admission eagain`
with the two-grain commit baseline, or `--mixed-admission park` with
`TIDEFS_ARENA_QA_MIXED_ADMISSION=1` added by the runner. Both modes trace
one wide and one narrow FUSE WRITE against independent files in the
same Pool. `compare.py --compare-mixed` runs matched application writes
and `fsync` on two clients and reports each client's p95 latency.

On `experiment/arena-split-host-post`, `--split-post` exercises a wide
WRITE whose first host job has started when the second post returns
busy, fails before send, or loses its terminal result after acceptance.
Use a private `tidefs-arena-mount` binary built with `rustix/use-libc` so
its packet send and receive calls reach the test interposer. In this
pinned tree, that build also needs two temporary casts in
`crates/tidefs-linux-fsverity/src/pack_move.rs`: use `wire::STATUS as _`
and `wire::SUBMIT as _` for the ioctl request constants. Neither the
mount changes nor the interposer is for an installed binary. The host
service and seeder use their ordinary experiment binaries.

On `experiment/arena-whole-host-post`, set
`TIDEFS_ARENA_QA_WHOLE_HOST_POST=1` alongside the wide-write opt-in.
`--whole-post` checks saturation, owner death with a worker still holding
custody, and the wide publication cuts. Run `compare.py --compare-whole`
for the one- and two-client comparison against split host posts and
OpenZFS. This is a private experiment and does not change installed mounts.

## Compact checkpoint READ fixture

On `experiment/arena-compact-checkpoint`, build the private binaries on
Linux with the `compact-arena-qa` feature:

```sh
cargo build --locked \
  -p tidefs-posix-filesystem-adapter-daemon -p tidefs-pool-import \
  --features tidefs-posix-filesystem-adapter-daemon/compact-arena-qa \
  --bin tidefs-compact-qa-mount --bin tidefs-compact-qa-media
```

Run `compact-read.py --bin-dir <build-directory> --disposable-host
<exact-hostname>` as root on the named disposable guest in a private
mount namespace. The runner creates fresh regular files and two
read-only mounts. With one READ held inside the shared worker, it checks
same-Pool completion at cap two, refusal at cap one, and cross-Pool
completion at both caps. It also checks exact selected bytes, cold
payload and delta refusal, and recovery after losing the host READ
service. The runner supplies the `tidefsd <poolname>` argument. This
fixture does not exercise mounted writes or measure performance.

With the same private binaries, run `compact-write.py --bin-dir
<build-directory> --disposable-host <exact-hostname>` in the same kind of
private namespace. This runner uses `--write` and separate shared READ
and WRITE services. It checks aligned 128 KiB overwrites with `fsync`,
three checkpoint folds, disjoint and cross-Pool progress, staged-body
readback, and process cuts at the selector. It also kills the WRITE
service while a live mount awaits a terminal reply. The tests do not
simulate power loss or benchmark the format.

Add `--pair` to exercise one aligned 256 KiB FUSE WRITE to `alpha`.
The runner checks the actual FUSE request, one commit for both grains,
and exact recovery after cuts in a delta and in the eighth-write
checkpoint. It also checks a short second body, damage after the
worker's receipt, and a lost terminal reply. With two WRITE workers,
a held narrow write leaves enough credit for a pair on the other
Pool. A held pair leaves credit for a narrow write, but not another
pair. The test does not increase the host grain budget.

### Compare compact, immediate-tree, and OpenZFS

Build the compact and ordinary arena binaries in release mode. In the
same disposable disk environment used by `compare.py`, run
`--compare-compact clean` with `--compact-width 1` or `--compact-width 2`.
Use `--compact-grid 64` or `--compact-grid 256` to select one data
capacity. Give `--compact-scratch` a fresh empty directory directly
under the mounted scratch device. The device must be visible to the
OpenZFS file-vdev code; keep the test filesystem mounts in the private
namespace. Each arm uses a new preallocated member. The OpenZFS arms
separate same-size media from a measured free-space match.

For publisher counts, compile `publication.c` as a shared library and
then use `--compare-compact trace --compact-trace <library>`. Mount a
private tmpfs on `/run` first. Compare clean timings separately from
these instrumented rows. The trace counts publisher I/O, not total
member reads. The runner verifies live and retained contents after a
fresh import in both modes.

### Overlap two disjoint writes on one Pool

Use `compact-write.py --overlap` to run a two-grain write to `alpha`
against a one-grain write to `beta` on the same mount. The runner holds
the head body or publisher and checks that the tail body reaches the
member without becoming readable or acknowledged. It cuts both
publications and checks the exact selected prefix after reopen. This
mode uses the private mount option `--write-overlap`; `--write` still
admits only one flight.

Use `compact-write.py --peer-width` for the unreserved WRITE control.
Hold a two-grain write and a one-grain write in one Pool. A two-grain
write from the peer must return `EAGAIN` without touching its member;
a one-grain write must complete through the same broker before either
held write is released. Check both broker receipts against the exact
Pool and owner, swap the Pool roles, and verify both cold views. This
fixture does not configure the protected profile.

Use `compact-write.py --protected-width` to run the matching private
trial. The WRITE broker starts as `write-protected <sockets> <locks>
5 <leader-pool> <peer-pool>` with the same three shared workers. The
leader gets two jobs and three payload grains; the peer gets one job
and two grains. The fixed profile refuses unused or insufficient host
capacity declarations and ambiguous Pool identities before binding the
WRITE socket. An authenticated third Pool cannot borrow idle WRITE
credit and can still read via the separate READ service. The peer's wide
write must complete while the leader's two writes are held. Swap the
roles and verify all cold contents. These gates test admission and
mounted replies, not throughput or power loss.

Use `compact-write.py --protected-owner-death` to kill the mounted owner
with both of its WRITE providers held. The peer must publish a wide
write before either provider drains and another after only the first
drains. A replacement must report the delegated-I/O refusal and leave
the old import record and selectors intact until both providers release
custody. Then check the selected predecessor's exact data, reuse the
abandoned address under the new owner's epoch, and verify both cold
views and retained grains. Run both Pool orders. This is a process-cut
fixture; it does not simulate loss of power.

Use `compact-write.py --prepaid` for startup-only WRITE grants. This
mode pairs the `write-prepaid` broker with `--write-prepaid` mounts.
Registration sends the Pool ID and exact import record before selecting
a writable epoch. Each mount retains a control connection and uses its
fixed allowance before preparing a body. The WRITE ticket and staged
body use the existing transport. The grant remains charged through
publication on the mount. The broker still checks the exact import
record, live owner, and workload limits before dispatch.

This mode checks mount refusal without a broker and takeover after old
providers drain. The saturation case parks selection before the witness,
after the broker completed the body. The second write must still get
local `EAGAIN` without posting a body or advancing its birth sequence.
The other Pool can publish while selection is parked. The backlog case
fills the live WRITE listener with idle connections. It requires a local
`EAGAIN`, continued READ, and a successful retry on the same mount with
its original birth sequence after the listener drains. The restart case
leaves a WRITE unread. The surviving mount must reject a new WRITE
until it reopens and registers again. A separate case kills the broker
after a successful body result and before the publisher writes the
witness. The same publisher must finish that WRITE without a broker.
The mount must reject a new WRITE after the replacement starts. After
the client's `fsync` has returned, kill the owner and reopen read-only.
Verify that the selectors and the committed bytes survive. If the
fixture damages one staged grain after the broker dies, publication must
fail. A cold reopen must then return the predecessor. The trial assumes cooperating
compact mounts. It does not bound arbitrary descriptor traffic or
measure throughput.

Use `compact-write.py --queued-offer-restart` to park the protected
WRITE broker after it observes a readable mount connection and before
it receives the packet. Kill that mount owner. A replacement must
refuse to take the exact old import record while the queue survives.
Unlink only this fixture's WRITE socket name and verify that all compact
WRITE variants still refuse to start because the old broker holds the
socket directory lock. Kill the old broker to discard its queue, then
start a replacement. The old trace must remain empty and the abandoned
body must not reach the member. Check an exact WRITE from a fresh owner in the new epoch,
then a WRITE from the still-mounted peer in its original epoch. After
both clients return from `fsync`, kill each owner before its cold reopen.
Check the exact selectors and bytes for both Pools. Keep the peer's READ
live during the first reopen and repeat with the Pool roles swapped.
This fixture tests restart of the experimental broker and does not
exercise startup grant registration or power loss. Keep the private
socket directory itself stable for the whole run. The directory lock
coordinates compact QA WRITE brokers sharing that inode; it does not
replace the import-record custody check.

Run `python3 prepaid-transport.py --disposable-host <exact-hostname>`
on the disposable Linux guest to check buffer lifetime independently of
FUSE. The probe passes a fresh anonymous file to a child on a private
socket. The child maps it writable and closes that socket without
unmapping. The broker observes EOF, checks that a full write seal is
still refused, and checks that a future-write seal blocks new writes and
new writable mappings. The child's old mapping must still change the
exact original bytes without changing a separately allocated sealed file.
Full sealing must then succeed after unmap or child exit. The unmap arm
keeps the child's old descriptor open and checks that it cannot write.
Do not treat this probe as a test of provider drain, queued-file limits,
or mounted performance. A newly allocated file does not refund the
old file's charge.

`python3 test-prepaid-transport.py` checks the socket, descriptor, and
process join on local regular files. It does not exercise Linux seals.
The expected seal outcomes come from the Linux 7.0
[memfd implementation](https://github.com/torvalds/linux/blob/v7.0/mm/memfd.c),
[shared mapping checks](https://github.com/torvalds/linux/blob/v7.0/include/linux/fs.h),
and [shmem write path](https://github.com/torvalds/linux/blob/v7.0/mm/shmem.c).

`python3 test-prepaid-pipe.py` tests a fresh pipe per offer into a
broker-private buffer. It checks exact bytes after EOF, refuses short and
oversized input, and completes a second offer while the first is stalled.
It also duplicates a writer to show why receiving the promised byte count
is not EOF. On abandonment, close the old read end before reusing the
buffer. The stale writer in the fixture gets `EPIPE` and cannot affect
the replacement body. This does not account for kernel memory retained by
other references to the retired pipe.

A pipe transports bytes without accepting ancillary descriptors, but its
write end can change the pipe capacity under the
[Linux 7.0 resize rules](https://github.com/torvalds/linux/blob/v7.0/fs/pipe.c).
`python3 prepaid-pipe.py --disposable-host <exact-hostname>` sets a fresh
pipe to one page on the reader and attempts to grow it from the writer.
It checks whether the extra bytes fit or the guest refuses the resize.
The probe also checks that the old writer gets `EPIPE` while `FIONREAD`
still reports unread bytes in the retired pipe. A policy refusal is not
an immutable per-offer limit. Before choosing this transport, account
for outstanding kernel pages and descriptors
separately, and compare copies and wakeups with the sealed-file control.
Neither probe mounts a Pool or measures foreground performance.

`python3 prepaid-queued-custody.py --disposable-host <exact-hostname>`
queues one sealed anonymous body and two other file references on a
private sequence-packet socket. It kills the sender before the first
receive. A conflicting lock must still fail while that offer waits in
the queue. The receive arm checks the exact body and record and then
closes them. The discard arm closes the queue without receiving. Both
must then allow the conflicting lock. The Busy arms compare sending the
reply while the broker holds the files and sending it after release.
`python3 test-prepaid-queued-custody.py` exercises the same ordering on
local stream sockets and temporary files. Neither checks the TideFS
broker itself or proves a bound on arbitrary queued file references.

Use `--compare-compact mixed` to compare this workload against
immediate-tree TideFS and both OpenZFS controls. Use `--compare-compact
idle` with each `--compact-width` to compare one writer on the same
compact binaries with and without overlap enabled. Keep the two
results separate: the mixed comparison does not isolate the benefit
of overlap from the compact format change.

For mixed-writer phase timing, run `--compare-compact phase` with
`--compact-trace <library>`. This mode rotates traced and untraced
runs of the same mount binary. It joins owner and publisher records
by selected generation. The owner-to-worker interval includes local
request preparation and receipt collection; it does not isolate a
worker syscall. The ready-pair count reports consecutive jobs that
were both ready at the head's observed issue decision. It does not
predict scheduling under a new publication contract.

`compact-read.py` also holds all three shared READ slots across two
separately mounted Pools, each limited to two slots. A fourth `pread`
returns `EAGAIN` despite spare capacity in that Pool. Releasing a read
on the other Pool lets the retry proceed. The runner tests release in
both directions and compares the member images before and after the
reads. This is an admission test, not a fairness or throughput test.

Run `compact-write.py --authority` to exercise exact cold selection.
It injects `EIO` at each `fdatasync`, corrupts a selected successor after
one normal copy moves, and reinstalls saved authenticated witnesses. It
checks that the owner fences on either sync error, and that recovery
refuses a damaged winner or a stale witness with a generation gap. A
failed sync does not undo bytes already visible in this process-cut
fixture. The test does not model power loss or qualify a new selector.

`inline-cold.py` exercises the separately stamped inline intent
fixture. Run it on a disposable Linux host with `--bin-dir`,
`--scratch` and `--disposable-host`. The fixture CLI uses `inline-seed`
and `inline-cold`. Cold recovery emits three live and three retained
128 KiB grains after it verifies the complete window and releases the
import claim. Both compact mount modes refuse the inline stamp.

The `overwrite_arena::compact_qa::inline::tests` cases use the
`compact-arena-qa` feature and require root on a disposable guest.
They construct file-image recovery states. They do not qualify power
loss, mounted inline acknowledgement, fold, or reuse.

`inline-submit.py` runs the offline submitter on disposable media.
`inline-submit <member> <locks> <ids> <position> <mapping> <byte>` writes
one fixture grain filled with the given byte. Positions are 1 and 2;
mappings 0, 1, and 2 address `alpha:0`, `alpha:1`, and `beta:0`.
The submitter requires both copies of each prior record to match and
refuses gaps, conflicting retries, and occupied slots. It reports
success only after writing both copies, syncing the member, and reading
both copies back exactly. A process kill or failed call may still leave
one readable copy. Cold recovery can serve that view, but the submitter
will not append behind a partial pair. These checks do not model power
loss or enable mounted inline writes.

`inline-fold.py` fills both inline positions and runs `inline-fold`
against the same private stamp. A fold selects a canonical checkpoint
and leaves the old intent bank untouched. Before selection, cold open
reads the inline prefix. After selection, it reads the checkpoint and
reports zero replayed intents. The test cuts both publication waits,
cuts a retry, and verifies that a retry must sync even if the selector
copies already agree. The fixture does not retire or reuse the bank.

`inline-cost.py` counts successful member I/O for three offline windows.
It checks the order of writes, sync calls, and readbacks through the fold
and checks exact live and retained bytes on reopen. Run it with the same
arguments as `inline-fold.py`. The counts exclude custody files and
process overhead. They describe the member API, not device traffic or
latency.

`compact-write.py --closure` damages selected and prepared metadata
while the publisher waits before the witness write. The writer must
refuse without moving either normal copy. `compare.py --compare-compact
closure` compares exact page readback with metadata replay using the
same binary and the mixed direct-write workload. Use `closure-phase`
with `--compact-trace` to trace both arms. Readback still reads the
same pages from the member and verifies newly placed bodies before
selection. Both barriers and cold replay remain unchanged.

`compare.py --compare-compact fold-phase` with `--compact-trace`
compares checked fold construction with and without a second check of
its resulting allocation state. Both arms run the same binary, write
the same checkpoint pages, and use exact member readback before
selection. Compare the fold's build-and-dispatch interval, separately
from the barriers and body verification.

`compare.py --compare-compact write-phase --compact-trace <library>`
rotates untraced, owner-plus-publisher, and full WRITE traces from the
same release binary. The full trace joins the broker's authenticated
peer and ticket to the owner record on the guest monotonic clock.
`compact-write.py --write-trace` checks that the held pair spans the
gate, another Pool's narrow write completes, and a rejected pair
has no worker timestamps. Worker execution includes reopening and
checking the member, copying and hashing input, and placing the body.

`compare.py --compare-compact pair-read` compares the default two
scratch reads with an opt-in single read per WRITE pair. Use
`pair-read-phase` with `--compact-trace` to compare worker execution
and use single-grain requests as a diagnostic control. Both arms
verify both destinations and digests before either member write.

`compare.py --compare-compact admission-phase --compact-trace <library>`
compares WRITE traces with and without admission subintervals. It
separates packet decode, custody of the exact import record, record
read and decode, broker scope refresh, owner start lookup, and credit
accounting. `compact-write.py --write-trace` checks that the broker
rejects a stale process start after accepting the same peer once.

`compact-write.py --writeback` exercises an optional body writeback hint
on the compact WRITE service. It checks the hinted range and flags, a
hint that fails, an interrupted pair, and exact recovery at the existing
selector cuts. It does not qualify persistence on tmpfs.

Use `compare.py --compare-compact writeback-phase --compact-trace <library>`
to compare worker and publication intervals with and without the hint.
On qualified ext4 backing, use `writeback-matched` for the untraced
control, hint and OpenZFS arms. Both TideFS arms retain both syncs.

`trace-writeback.py` uses a dedicated ext4 whole disk on the named QA
host. It matches block requests to the file extents for one mounted
256 KiB WRITE and reports when the requests were issued. The fixture
parks the publisher at the witness write; use the untraced comparison
for throughput. An early block issue is not a durability receipt.

`compact-write.py --group` enables the private checkpoint-group candidate
on an overlapping writable mount. First hold the head until the tail's
exact broker receipt is visible. At the first normal copy, the grouped
arm reopens both writes; the same cut with grouping disabled reopens
only the head. In a separate test, hold the tail after admission and
check that the head completes without waiting for it. The fixture also
covers singleton writes, both barrier errors, selected-body corruption
and checkpoint reuse. For a damaged winner, both import modes must
report a closure error and leave the selectors unchanged. These process
cuts do not establish group frequency, throughput, or power-loss behavior.

On `experiment/arena-checkpoint-group`, run
`compare.py --compare-compact group-matched` after the mounted cuts pass.
Use the same binary for the unhinted compact and grouped arms, and run
OpenZFS standard on the same scratch device. This mode reports the existing two-client sync-after-each
workload separately from `burst-sync`, which syncs after every eight
writes per client and includes both final closes in elapsed time. Each
client waits for its own writes but does not wait for the other client
between writes. The burst removes intervening sync calls; it does not
force groups to form. Do not combine these modes in one throughput score.
A workload and member size get matched medians only when all three arms
pass in all three rounds. If an arm fails, keep the individual round
records for diagnosis. The runner reports the missing rounds and exits
nonzero. For each compact arm, the runner checks that all three selector
copies agree after timing and that the read-only reopen preserves the
entire frame, not just its generation. This check is outside the timing
and is separate from the owner-crash tests.

The `group-matched` baseline requests `O_DIRECT` on TideFS. It uses
ordinary application opens on OpenZFS. Run
`--compare-compact group-direct` separately to request `O_DIRECT` on all
three arms. Use an OpenZFS Linux module that reports `direct_write_bytes`
and `arc_write_bytes` in its per-pool `iostats`. The runner reads those
counters after warmup and again before draining the pool. It rejects the
OpenZFS arm unless the direct byte count advances by exactly the timed
application payload. The separate ARC byte count can include other pool
activity. This checks application WRITE routing, not equal member-device
caching or physical durability behavior. Keep the two modes' results
separate.

The private media command `census <member> <pool> <dev> <dataset>` reads
its key from standard input. At a quiescent cut it verifies selector
convergence and replays the selected metadata, including a partial delta
chain. It does not claim ownership, repair media, or verify body bytes.
The benchmark runs the census outside both timed windows, checks each
inode's version advance against completed writes, and derives pair
counts from the difference between writes and publications. The compact
arms then reopen read-only and check the exact timed selection and live
and retained bytes. The OpenZFS arm checks the live and retained contents
after export and import. The device counters include all I/O on the
scratch disk during the timed window, not just publisher calls.
