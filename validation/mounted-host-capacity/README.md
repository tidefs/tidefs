# Shared host I/O capacity on two mounted Pools

A posted singleton checkpoint now uses the same reserved Barrier port
for a read-only observation after each of its two durable operations.
Count four terminals, not four syncs. A reused dependency still adds its
own check. The exact TIO5 registration requires Barrier mask `138`;
reject `10` before any loan, even for an otherwise compatible provider.

This acceptance test targets two risks in mounted `pool import`: each owner
might silently create a private set of workers, or one stalled close might
occupy every path to both Pools. The failure cases also check who can safely
reuse a member after an owner or provider dies. This directory contains test
source, not results or a throughput claim.

`read-hot` first requires one member transfer per cold one-leaf file.
At refault the test stops a READ worker lending the sealed frame that
contains the 4 KiB fixture at a **nonzero** offset. It rejects a new
4 KiB memfd copied from the original return. The client must see the
exact selected bytes, without framing, through a cache hit with no
new member read. Run with both one and two READ workers.

## Invocation

**Only on a disposable Linux QA VM, as root.** Use a trusted, dynamically
linked CLI staged from this checkout, not a system installation. The VM must
have no existing Pools, services, runtime directory or unrelated workloads.
Provide at least four effective CPUs with no tighter cgroup quota, `/dev/fuse`,
util-linux (including `unshare`), Python 3.11+, a C compiler and an executable,
root-owned scratch directory outside `/run` with 4 GiB free. Use a short path
without whitespace. Run from the checkout with the adjacent failure fixture.

```sh
python3 -I -B validation/mounted-host-capacity/run.py /qa/bin/tidefsctl /qa/scratch --disposable-guest
```

Use `--only CASE` to reproduce a single case from the tables below. A single
width does not establish the contrast. All trials use new file devices and
new mountpoints. The lane cases also require Linux ptrace syscall-entry
reporting, matching kernel headers, and permission to trace the disposable
provider child. Do not change host-wide tracing policy for this test.
The controller uses a private mount and PID namespace, a private `/run` and a
per-case runtime bind. Only the explicitly started `tidefs-io` child receives
the compiled `../mounted-close-member-write-failure/fail.c` interposer.
No device paths or existing Pool names are accepted. This deliberately kills
owners and providers. Never use a development workstation or shared runner.

## Immediate refill

Add `--only reclaim-2` to the command above. This extra case runs separately
from the default worker matrix and allows ten minutes. It uses a single
preallocated 64 MiB member, one root mount with `noatime`, a width-two
provider and no injection. It checks two failures: a spurious file sync
error after a reclaim publication and premature `ENOSPC` on the next file
after a synced deletion.

Keep a 128 KiB survivor. Write new files in 128 KiB pieces, syncing each
file even after a partial write. Exercise new empty files and timestamp
changes near capacity. Only create, write and timestamp edits may refuse
space. Every successful edit must survive directory sync, export and
reimport. After removing the new files, sync the directory and immediately
start the next fill without a delay, retry, extra sync or remount. Repeat
for three fills in total. Require at least 32 MiB of new data per fill to
reject an early collapse. This is a regression bound for this fixture,
not a general free-space guarantee. Below that limit, stop filling, scrub
and check the synced prefix on a fresh read-only import. Report the early
refusal as a failure even if those checks pass. Never retry a refused
write to reach the limit.

`events.jsonl` includes create latency, refusal points, accepted sizes
and scrub results. Check names, file lengths, exact contents and requested
modification times, including a final read-only import with a new owner
and provider. Reap the private provider after every clean export and
check the new peer on import. The previous one may exit when its last
Pool releases the service. A scrub must verify every scanned block.
This is not a timed comparison with another filesystem.

Use `--only reclaim-live-2` for the continuous mount case. It applies the
same checks to eight fills, but keeps the same owner, member and provider
through all seven delete and refill boundaries. Check the live image at
each fill, then export, reopen, verify, scrub and perform the fresh
read-only check. Reopening between cycles can mask pressure because the
next owner starts with new reclaim scheduling state.

### Observe reuse on the member

`--only reclaim-reuse-2` runs the continuous case with one additional
survivor. Keep the eighth 1 MiB file open across all eight fills. After
the first eight creates in each fill, replace that file in 128 KiB writes
through the same descriptor and call `fsync`. Read the replacement both
immediately and after filling the member. Never count the replacement or
an earlier fill's survivors toward the 32 MiB minimum for new files.

Read the disposable member before each overwrite and after each fill.
Locate uncompressed chunks by inode, logical index and the SHA-256 digest
of the expected bytes. Relocation can move the chunk and receipt separately.
Match the receipt by its subject key and the next record sequence in the
same image. Check both frames, the payload length and receipt generation.
Skip ambiguous locations and overlapping records. Count only whole
4 KiB pages inside file data. For each pair of successive fills, require
new files to occupy pages held by deleted files. In at least one fill,
require a file created after `fsync` to occupy a page from the overwritten
file while the original descriptor is still open. Each reused address must
have a different inode, key and content and both a newer record sequence
and a newer placement receipt generation. See `member-reuse` in
`events.jsonl` for byte counts and an example address per observation.

This structural check does not choose a root, authenticate the member or
show that the allocator had no intermediate uses for a page. Scrub and
the fresh read-only import still have to pass. The member reads perturb
timing and are absent from the other refill tests.

## What must be observed

Both foreground owners must identify the same explicitly launched peer via
`pool status --json`. The test constrains only the pre-exec provider child's
CPU set (two versus four visible CPUs). A per-import barrier slot is **not**
a worker count. The controller checks the actual named threads under the
provider PID and rejects a different width. Owners and clients inherit their
ordinary guest CPU set. There is no product affinity change.

A marker on A's member parks the provider inside the real close barrier.
A must remain pending, without release or a completed barrier. Independent
handles on each mount must return exact cold bytes and accept a younger
write visible to another handle. Live per-owner terminal counters must advance
on the read and write-input lanes. Provider task I/O and the member-specific
gate supplement those counters. A terminal event alone can be an error; a
client cache hit alone is not evidence that the peer ran the request.

| Scenario | Before releasing A | After the cut or release |
| --- | --- | --- |
| `close-1`, `sync-1` | B holds its own port but its close or fsync cannot finish on the occupied worker. | Both finish. Explicit sync of both file versions on both Pools must survive owner loss. |
| `close-2`, `sync-2` | B completes the chosen syscall and advances its barrier counter while A still waits. | Both acknowledged images on each Pool must survive. |
| `service-cut-1` | Kill the service with A held and B queued. | Both calls must fail, both imports must report loss and reject further sync. Expect the original files. |
| `owner-cut-2` | Sync B’s files separately while A waits. Only the requested new body may be on media after the first sync. Kill A, not the service. A new foreground importer must fail specifically because of delegated member I/O. | The exact record must become available after service drain. B retains both explicitly synced images, not the later unsynced rewrite. A recovers the original. |

## Native READ and physical WRITE cases

`read-hot` first reads a cold 4 KiB file on each Pool. Require exactly
one physical READ completion per file: the content manifest and the
single adjacent chunk arrive together with both placement receipts.
The next read must use a window, with no new member completion. The
isolated `adjacent_read_checks_every_frame_and_the_manifest_generation`
test damages each frame in turn, rejects the wrong generation and checks
that a short window stays inside the verified chunk.

These cases mount a child dataset of A at a separate path. A and B have
different owner PIDs but must name the same service. `lane_gate.c` traces only
that service's named test workers. It stops them at the real `splice` or
`pwrite64` entry, matches the member inode or the sealed fixture bytes, and
detaches on an explicit controller message. It does not change syscall
arguments or results. The controller waits for syscall and owner-port
witnesses, not a timed pause. Deadlines are failures, not evidence of queueing.

| Case | What must happen before release |
| --- | --- |
| `read-cold-1`, `read-cold-2` | A's child first reads after reopening; a READ worker is held on A's member. B's first read posts at width one and completes at width two. Exact bytes and an increase in `read.member_terminal` are required. Independent `write_input.terminal` advances while READ is held; that proves preparation, not physical WRITE. |
| `read-hot-1`, `read-hot-2` | Warm both roots with member reads, then discard their kernel pages without requesting direct I/O. Hold A's splice from the sealed cache image. B's cache read posts at width one and completes at width two. Require adapter cache hits and `read.window_terminal` increases without new member terminals. Normal child mounts use the cold case, not the root's buffered retention policy. |
| `write-1`, `write-2` | Park one funded prefix in each Pool (B is posted but cannot enter the syscall at width one). Close A's child file; a named WRITE worker must stop at A's member `pwrite64`. B's detached install posts at width one and advances `write.install_terminal` at width two while the WRITE gate is still held. A cold child read must complete while WRITE is held. |
| `read-vs-write-1` | Hold A's cold child member read and B's prefix. B must fetch its write predecessor and finish an independent physical WRITE on the sole WRITE worker while the sole READ worker is still held. Count `write.predecessor_terminal` and `write.install_terminal` separately. |

The WRITE cases target the detached placement path, not plain writes or
closes: a quiet close normally uses a protected prefix on BARRIER. A staged
prefix makes another file in the same Pool eligible to try detached
placement. If the mounted product refuses that placement, serializes it before
posting, or cannot show the physical syscall and terminal, this case fails;
neither a prefix pwrite nor a successful WRITE_INPUT preparation can make it
pass. A returned physical install is not a close or a durability guarantee.
Release the prefixes, require the client syscalls and explicit sync to finish,
then verify the root and child contents after the owner cuts.

The controller stops the exercising owners without export, replaces the
provider without injection, and uses fresh read-only mounts to compare the
entire directory and the exact contents and lengths of every file twice.
Cold means new owner, FUSE mount and service, not eviction of Linux page cache
or loss of device power. The old-image expectations are for these specific
pre-publication cuts, not an assertion that every unacknowledged write is lost.

## Mounted read timestamps

Run the new cases with `--only read-atime-relatime-1`,
`--only read-atime-strict-1`, `--only read-atime-noatime-1`, or
`--only read-atime-wb-1`. They are also appended to the full matrix.
Each uses a fresh Pool and the same disposable guest rules. The timestamp
fixture sets atime older than mtime before export, then reopens the mount.
Relatime can advance on readable open, so set the old timestamp again on
those open handles before the held checkpoint. Only the cancellation
probe uses aligned direct I/O: a buffered page miss can use readahead and
leave no kernel request tied to the interrupted client.

The first three cases hold the root's real prepared checkpoint barrier and
issue reads on other handles on that **same mount**. Require exact installed
bytes, a FUSE READ reply, a hosted READ terminal, and a handle-bound
`statx(AT_EMPTY_PATH | AT_STATX_FORCE_SYNC)` with a real FUSE GETATTR reply.
The old atime must advance once under `relatime`, advance on both the first
and refaulted READ under `strictatime`, and stay unchanged under `noatime`.
Reads must not change mtime or ctime. The barrier and selector witnesses
must stay held until explicitly released; joining the original checkpoint
must not lose the visible timestamp or select an extra root.

The negative controls require an unchanged timestamp for a hosted READ with
`O_NOATIME` on the observed request, a mounted EOF read, and a real member
READ interrupted with `FUSE_INTERRUPT` for its exact unique. The interrupted
client must report `EINTR`, and provider custody must settle without an
atime effect. The EOF case records whether the kernel actually sent a READ;
if Linux answered from inode size, it covers mounted EOF only, not the
daemon's empty-result branch. The writeback variant repeats the existing
write-only page-fill and mapped `FUSE_WRITE_CACHE` witnesses and checks that
the internal page fill leaves atime unchanged. It does not replace the
original `writeback-native` case. Cold recovery still compares exact file
contents; the cases do not assert crash durability for a read timestamp.

## Failure artifacts

Each printed private trial directory contains a monotonic event log, process
logs, status responses, client issue/result records, member images and private
runtime files. Keep the whole directory and controller stderr on failure. The
controller attempts to capture task I/O, wait channels, descriptors, locks and
mount state **before** cleanup. A trace, missing width, timeout, unrelated
import rejection, wrong bytes or missing lane movement is not a pass. A
`PASS` file is written only after verification and cleanup. An external kill
can leave only the flushed prefix. Treat scratch as sensitive. Discard the VM
after collecting the selected evidence; never transplant its runtime records.

## Worker-slot contention and mounted primitives

The provider and mounted owners use the same node roster for additional
workers. With no configured policy, they use automatic lock files in
`/run/tidefs/host-io`; CPU views of different sizes use suffixes of the same
roster, sharing the last slot. A configured `/run/tidefs/worker-slots` policy
takes precedence at startup, including a limit of zero. The Pool's own
extra-worker limit still applies. Optional primitive gangs leave one slot
free in each budget; the roster does not cap base lane service or inline
work.

Set or change the configured roster only after draining all affected owners
and stopping the provider, before restarting either. Do not switch between
automatic and configured mode or replace slot files while workers are live:
existing processes keep their open lock files, so the two sets would not
enforce one shared limit.

These cases clamp the mounted owners to four CPUs without changing the
controller's affinity. The provider keeps its two/four CPU view and one/two
READ workers. Slot holders are separate processes opening independent
file descriptions under the trial's private `/run`.

| Case | Required observations |
| --- | --- |
| `auto-slots-1`, `auto-slots-2` | No explicit policy. Mounted owners with four effective CPUs populate the private `worker-29..31` suffix; the narrow provider shares `worker-31`. While a peer holds all three locks, A enters its base READ but B stays posted. At width two B finishes after the locks return while A is still stopped; at width one it waits for A. Run two rounds on disjoint keys, first releasing normally, then killing the lock holder. At width two the second round also stops B at its member syscall and requires exactly one occupied node slot while both workers are stopped. |
| `explicit-slots-1`, `explicit-slots-2` | Same contention and two-round observations, with three administrator slots and a separate two-port import cap. Reject creation of automatic identities. Count actual member terminals and confirm both imports return their READ ports. |
| `primitive-slots-2` | On each mounted Pool, scrub an 8 MiB data fixture while a peer holds the two optional automatic slots. Require live-owner clean findings and verified SCRUB lane activity but no `primitive_dispatches.verify` increase; the last slot must remain independently lockable. After release, require actual verify dispatch on each Pool and eventual acquisition of all three slots. Check exact fixture bytes after fresh read-only import. |

`primitive-slots-2` also distinguishes load from a shortage of slots.
Stop one cold READ at the member and one WRITE input on its sealed image,
both on A's root. Check the two posted base requests, zero extra port
debits and independent acquisition and release of the entire roster.
Scrubbing A must now increase the deferral count without dispatching a
verification batch. B must still dispatch. Release the READ only: A must
use verification workers again before the write can finish. Check all
three scrub reports, exact READ bytes, sync of the resumed write and
recovery of that write as well as both 8 MiB fixtures. This exercises the
scrub verifier under foreground load, not a foreground checksum handoff.

Use `--only` for an individual trial. CPU quotas can make effective
parallelism differ from affinity; the worker counts and roster suffix are
part of the required fixture. The primitive trial requires a mounted layout
whose real chunks qualify for bounded hosted scrub and whose verification
wave meets the shared-worker threshold. If it does not, retain the evidence
and treat the positive activation as unwitnessed, not as success. The trial
measures verification, not codec, encryption, or parity activation.

These tests don't count base workers against the optional roster or infer
one Pool's cap from another's port count. They do not prove starvation
freedom, worker fairness under sustained load, or byte-level durability
under power loss. Do not edit the live policy or reuse an allocated runtime
between cases.

`sync-vs-input-{1,2}` distinguishes a request that owns an input slot from
one that the filesystem has accepted. On one mount, B's buffered write returns
first. Hold A's unrelated `pwrite` in the provider's `F_GET_SEALS` on the
exact fixture image. B's subsequent `fsync` must return with a new barrier
completion and A still outstanding. At width one, kill the owner **before**
releasing A and recover old A and new B. At width two, release A, require
its write reply, sync it and recover both new versions after an owner cut.
This does not authorize passing a selected root, an earlier accepted write
in B's dependency set, a same-inode request, or a mount-wide sync.

## Full fsync while another file on the same mount is closing

Use `--only same-fsync-cut-1`, `same-fsync-rejoin-1`, `same-fsync-loss-1`,
`same-fsync-reverse-1` or `same-fsync-ordered-1`. Like the sibling cases below, these use one
raw member and one WRITE worker. Here both descriptors belong to the same
writable root mount. The unrelated attachment supplies a cold read and a
second dataset whose root and reclaim queue must not change.

Overwrite two distinct existing files, B then A. Stop B's duplicate close
at its ordinary member append, then stop A's duplicate close on its disjoint
WRITE. Release B alone. Require B's full FSYNC to reach the original FUSE
session behind A's FLUSH. Both operations already own their bytes. This is
not a test of progress past work waiting for input admission.

- **Cut:** require both member barriers and the successful FSYNC reply with
  A still stopped. Drop the kernel page and read pending A through FUSE from
  a third handle. Kill the owner and provider without resuming A. A fresh
  read-only import must return new B and old A.
- **Rejoin:** instead let the original WRITE finish, then sync A. Check its
  original receipts and unchanged bytes. Recover both overwrites.
- **Loss:** kill the provider before the final sync returns. Require `EIO`
  from B's FSYNC, A's close and a later sync. Both normal selectors and the
  witness were already visible to the kernel. Recover that exact choice
  without A. This is process failure, not simulated power loss.
- **Reverse:** admit the same two overwrites A then B. Keep physical order
  unchanged. As in Rejoin, B must select and A must remain readable while
  its WRITE is stopped. Resume that same WRITE and recover both files.
- **Ordered:** also admit A first, but issue only a partial overwrite of A.
  A cold read must finish but B's sync must wait, with no barrier activity
  or selected change. Release A, sync both and recover the exact patch,
  including the unchanged bytes on both sides.

## Root fsync across a sibling filesystem's install

Run `--only sibling-fsync-cut-1` and `--only sibling-fsync-rejoin-1`
separately. Both require the TIO5 provider, a singleton raw file member,
and the local sync policy without the `data-policy` feature. There is only
one Pool owner. **B** is its root mount (`mnt-a`); **A** is the attached
child (`mnt-a-child`). The fixtures use the same local inode number in
the two distinct datasets.

1. Both overwrites must return without member publication. Close only
   B's duplicate descriptor, not its retained fsync descriptor. Stop
   the real Barrier worker at the ordinary close append. While it is
   held, close A's duplicate and stop the real Write worker at a
   disjoint install range on that same member. A's accepted bytes are
   not a dependency of B's checkpoint.
2. Release B's prefix and require its close to finish without changing
   the canonical choice. Do not release A. Issue B's full `fsync` and
   stop the Barrier worker at the prepare `fdatasync` and the selected
   `fsync`, without detaching between them. The controller checks the
   exact normal/witness selector copies, predecessor and Pool generation,
   and that the prepared root leaves A's dataset and queue references
   unchanged. Both mounts must supply an independent file read through
   the member READ lane while prepare is held.
3. Release the full sync. Require B's successful reply and exactly two
   new Barrier terminals while A's Write syscall remains stopped and
   its member range remains byte-for-byte unchanged. A serial fallback
   or a clean fsync with no new root cannot satisfy this check.

The **cut** case kills the owner and then the stopped provider without
resuming A. Fresh read-only mounts must recover B's new bytes and A's old
bytes from the captured choice. The **rejoin** case resumes A's original
install. Because the named attachment retains auto-commit, A must select
its successor before replying to the close. A later explicit `fsync`
must succeed without changing either dataset root or replacing the original
install. At most one adjacent queue-only reclaim selection may occur
between close and the owner cut. If it precedes the first sample, use
its exact parent receipt to verify the close before issuing `fsync`.
Require consecutive generations, identical dataset rows and a changed
queue. No skipped or unrelated root can satisfy the close check.
The successor must preserve B's dataset/queue references, and A's
original placement receipt generations must be older than B's. After
the owner cut, fresh read-only mounts must recover both new versions.
This checks the close acknowledgement boundary, not whether A's
checkpoint ran inline or posted to the provider.

These are process cuts, not tests of power failure or hardware caches.
The raw parser checks structure and ordering; the fresh importer checks
the selected roots. If a staged build or
fixture cannot reach the exact hosted routes, keep the artifacts; do
not substitute a different gate or consider a successful serial sync
equivalent.

## Read-only named sibling during a writable root hold

Run `--only ro-sibling-held-1`. The writable root and the read-only
named filesystem have separate kernel FUSE mounts but share one Pool
owner and TIO5 host registration. The trial stops the real root Barrier
worker at three points: the ordinary close append, the checkpoint's
prepare `fdatasync`, and the final selector `fsync`. At each stop a
cold read from the child must finish on that registration's member READ
lane. The child then issues `syncfs`, directory and file `fsync`, a
duplicate close (FLUSH), and final directory and file closes. Match each
operation with a successful reply on the child's real `/dev/fuse`
channel, including RELEASE and RELEASEDIR after userspace `close()`
returns. The observer logs headers only. At every reply the root must
still be blocked, all three raw selector copies must match their
stage-specific bytes, and WRITE, WRITE_INPUT and Barrier activity must
be unchanged. Recovery after the root finishes must see its new bytes
and the child's original bytes.

This trial needs a Linux kernel that forwards `FUSE_SYNCFS` and a
dynamically linked CLI whose native FUSE device I/O can be observed. A
read-only superblock can short-circuit `syncfs`; the fixture remounts
only the disposable child's superblock through a temporary private bind
and removes that bind before opening the test handles. It requires the
actual client mount to remain read-only and the TideFS adapter to have
been created with `--read-only`. Missing opcode 50 is a failure, even
if the client syscall returned zero. Linux 6.8.0-147-generic did not deliver
the opcode in a disposable guest. Use a kernel offering `FUSE_HAS_SYNCFS`.

## Native writeback with kernel page fill and a synchronous mapped write

Run `--only writeback-native-1` on a disposable Linux guest with a
dynamically linked CLI. This case enables `--writeback-cache` on the
ordinary writable root. The observer records FUSE headers and I/O handle
and flag fields, not file data. It does not construct or modify requests.

1. A userspace read on an `O_WRONLY` descriptor must fail with `EBADF`
   without sending a FUSE READ. A partial write on the same cold file
   must trigger a kernel READ which reaches the real member READ lane.
   Stop that worker and require the kernel READ and the partial write
   to remain pending until release. Recovery checks the untouched
   bytes on both sides of the patch as well as the new bytes.
2. With no other descriptor open on a second file, fault in an
   `O_SYNC` shared mapping, modify it, and call `msync` through
   `mmap.flush()`. Require the actual kernel `FUSE_WRITE_CACHE` bit and
   the same handle used to read the mapping. At the real provider's
   final selector `fsync`, the original WRITE must still lack a reply,
   and an unrelated cold READ on the same mount must finish on the
   member lane. Preserve the member image at this choice, before any
   subsequent timestamp callbacks. After release require the original
   WRITE reply and protected barrier terminal. A separate timestamp
   SETATTR on that handle and its FSYNC may select a successor. Only
   charge the extra prepare and selector barriers after verifying the
   ordered FUSE replies, the exact parent and the unchanged child root.
   Otherwise require only the original final barrier and allow at most
   an adjacent queue-only update. Reopen **both** the cut image and the
   final image with separate fresh services and read-only mounts, checking
   every file. The cut is a process-visible snapshot, not a power-loss
   simulation.

The case refuses to qualify a kernel that does not generate these frames,
a guessed/temporary write handle, or a storage fallback that never
reaches the held worker. In particular, a later FUSE FSYNC cannot stand
in for the original WRITE's protected checkpoint.
