# Replication, client coherence and fencing

**Design candidate.** Use one replicated transaction domain per pool, not separate consensus groups for individual files. A rename, volume resize or dataset snapshot cannot be half committed because two independent shards made different decisions. Cross-pool operations are refused or performed as an explicit copy, never advertised as atomic rename. The reference cluster has three voting storage nodes, in three independent host/power/device failure domains; operation requires a majority and tolerates one crash-stop/unavailable voter. Local mode uses the [local commit path](pool-recovery.md), not a one-node imitation of a peer protocol.

## Which state is replicated

Use [Raft's extended protocol](https://raft.github.io/raft.pdf), including persistent term/vote/log, log matching, current-term commit rule, a committed current-term entry before linearizable leader reads, and joint consensus for reconfiguration. No lease-based reads. Timeouts trigger elections/retries only. The replicated state is the *logical* catalog, namespace, volume data/ranges, durable client sequence results, attachment grants and operations-in-progress. Physical free lists, placement addresses, local frame receipts and FPGA slots remain per node. A log entry identifies deterministic commands, input identities and content, not the leader's physical block addresses. Any nondeterministic value such as a timestamp, new object ID or chosen short-write count is fixed in the replicated entry, never generated independently during apply.

Reference entry is self-contained: embed the new canonical data/metadata frames or reference older committed content guaranteed reachable on **each** log holder by ordered prefix installation. Do not vote/ack for a hash-only log that may win election without access to the bytes. A new follower cannot acknowledge a checkpoint or its following suffix until the full checkpoint image and transitive frame closure are locally stable. Truncate an old prefix only after durable installation of such a checkpoint plus last included index/term, applicable configuration and dedup state. Never conflate truncated *uncommitted* suffix frames with committed GC candidates still present in other checkpoints.

## Mutation and read paths

1. Authenticate the peer/client session and bind pool, authority epoch and principal. Validate bounded command shape. Leader allocates a log index and term. It orders conflicting mutations against one deterministic catalog; re-evaluate state-sensitive preconditions at apply so a concurrent create or quota change cannot produce two grants. An operation is identified by `(session ID, sequence, request digest)`, not a transport request number.
2. Each voter persists updated term/vote before granting a vote. On append it checks predecessor index/term, reconciles conflicts according to Raft, ensures frame closure and writes the local logical entry to durable media before returning `STORED(index,term)`. The leader's own copy counts only when stable. A [hardware local receipt](fpga-participant.md) can supply evidence for a frame, never for a vote, an entire entry, or a majority.
3. For an entry in the leader's term, advance commit through a majority of distinct current voters (majorities of both configurations when jointly active). Prior-term entries become committed through that current-term prefix, not merely by counting their replicas. Persist/apply in index order; expose the new logical root, dedup result, epoch changes and accounting as one state-machine transition. An application success requires committed index and applied result under the requested durability profile. A stable follower does not serve the new value just because it has the entry.
4. Leader read barrier: first establish leadership for the current term, correlate fresh quorum confirmations to this read round, capture a committed index at or after the read's invocation and wait until locally applied through that cut. Serve one immutable root snapshot. Do not satisfy a fresh barrier using delayed heartbeats for an earlier round. Reads from immutable named snapshots may use a locally verified root plus valid access authority. Follower reads of mutable state without a current barrier are outside the profile.
5. Unknown reply: the client retries the **same operation ID and digest**. The first accepted result and mutation commit together. Same ID with different bytes is an error. Reference uses one unacknowledged mutation per session; clients needing parallelism allocate independent streams in the registered session. Each stream has a persistent last-applied sequence/digest/result; duplicates at that sequence get the original result, older ones are refused without effect, gaps are refused. Advance only after the client durably records its prior outcome as required for its recovery model. Closed sessions keep a rejection high-water mark or irrevocably unique tombstone; never recycle IDs or silently accept an expired request as fresh. Admission bounds sessions/streams to prevent unbounded dedup memory. No protocol can recover a caller's intent after it loses all identity and supplies a new request ID.

## Membership, ownership and cache domains

Reconfiguration is a replicated operation. Admit one change at a time; catch up a nonvoting learner including data closure before promoting. Implement the extended Raft joint configuration activation and quorum rules for **each participant's latest log configuration**, including election and commit; do not substitute a simple switch at an arbitrary local apply time. Use overlapping majorities until the final configuration has committed. Remove the old member's authority and obtain physical storage fencing if any shared medium/DMA aperture could survive removal. Two independent initial clusters with the same pool identity must never bootstrap from the same media. When quorum cannot form, halt writable progress; no automatic force-import forks history.

A client can observe a cache hit without asking a leader. A valid Raft election therefore **does not fence Linux page tables, directory caches or in-flight guest DMA**. Separate two access profiles:

| Profile | Who can serve reads or mutations? | Ownership transfer |
|---|---|---|
| Exclusive writable kernel attachment | One admitted FUSE/native/virtiofs cache domain per dataset. Other processes within that kernel share its VFS. Distinct kernels may read separately named immutable snapshots but cannot concurrently mutate the live dataset. Every persistent mutation still needs quorum. | Commit a revoking state. Old attachment stops new admission, drains and invalidates caches/mappings/queues, resolves pending mutations, and confirms quiescence. Alternatively obtain an external fence proving the host/VM is stopped **and** cannot reattach or reach media under old credentials. Then commit a higher attachment epoch before the successor starts. Without fence evidence, remain unavailable rather than create two live viewpoints. |
| Multiple live clients | Native verified client supports strict shared access using a common operation gate before any user-visible cache hit or mutation. Baseline takes a per-dataset grant for one logical syscall-sized operation, serializes conflicting operations, validates each read against a current root/commit index, and serves no indefinite cached reading permissions. Multi-step operations hold the grant or pin the read root through their final response. | No autonomous stale-use capability, no writable shared mappings, no long-lived dirty uncommitted pages. Revoke or externally fence any client that might still expose its grant before reassigning it. Use a committed monotonic epoch; no time-based takeover. Guest/stock FUSE may join this profile **only** if all bypasses and syscall splitting are controlled at the originating kernel. Otherwise admit it only to the exclusive profile. |

The [read/write delegation profile](delegation.md) amortizes that per-operation
authority round trip for a mediated cache domain. It records multiple readers
or one writer, recalls incompatible holders, and waits for exact returns or
an external fence before transferring rights. This is a design extension, not
an enabled optimization in the stock mount or a change to write durability.

An operation gate for the strict multi-client profile must include pathwalk/dentry checks, attributes, IO, and kernel-served returns; a callback-only module cannot mediate an already-authorized generic kernel cache hit. Use zero/validated cache lifetimes, dentry revalidation with RCU-to-sleepable fallback, direct I/O, explicit native read-view pinning, and no shared mappings; identify any unmappable VFS behavior as a refusal or a required kernel adapter extension. The strict profile is a separate **port/design obligation**, not a blanket claim for stock Linux. Loss of an actor during a read can delay takeover when that actor retains serving authority. Term, membership generation, storage allocation generation, client capability epoch and guest/FPGA reset generation are distinct types. `epoch++` alone cannot stop old side effects.

## Messages and bounded progress

The canonical wire envelope is versioned, length-prefixed and little-endian: 4-byte magic, u16 major/minor, u16 type/flags, u32 header length, u32 body length, 16-byte pool UUID, 16-byte sender ID, u64 sender incarnation, u64 correlation ID, u64 term and u64 config generation. Bind the complete message to authenticated, authorized peer transport; message signatures are not implied by content digests. Frame limits: 1 MiB per RPC, bounded chunk index/count, zero reserved fields, no ambiguous trailing payload. Decode/validate lengths and required feature bits before storage access; refuse unknown mandatory major/minor features. Never reuse wire identities as guest descriptors. A disconnected stream does not roll back a delivered command.

| Family | Decisive fields and meaning |
|---|---|
| Vote / reply | Candidate, term, last index/term and effective config. At most one durable vote per term per voter. Stale terms cannot mutate authority. |
| Append / reply | Leader, prev index/term, ordered entries with term, entry digest/payload and leader commit; reply gives durable matching index or conflict hint. Duplicate exact data is idempotent. Higher term forces step-down before reuse of any grant. |
| Checkpoint / reply | Snapshot ID, last included index/term/config, total bytes/chunks, root digest, per-chunk identity and verified durable closure. Partial chunks stage away from live roots; complete install is a single pointer transaction. |
| Read barrier / reply | Round ID, current term, config and committed boundary. Correlation is scoped to the current leader incarnation; cannot turn one follower response into two votes. |
| Client invoke/result, session/attach/revoke | Principal, dataset/volume, operation ID and request digest, attachment epoch, expected generations and response/result. A fence receipt records which external resource actually quiesced. |

Bound targets to 3 voters plus one learner in reference experiments. Cap in-flight append bytes and stage checkpoint chunks with independent control/heartbeat credits so data backpressure cannot deadlock the control plane. Large mutation operands stage as immutable content in bounded transactions; a logical transaction beyond single RPC requires a chunked, authenticated session with a durable manifest before each voter's acknowledgment. Partial staging has no service-visible name and is reclaimed only after decision or safe abandonment. Authenticated channels can lose, duplicate, delay, reorder or reconnect; handlers must remain safe. Liveness needs a surviving majority with stable media, eventual message delivery and election stability, fair workers and enough admission space. A time-to-recover guarantee additionally needs quantified bounds on those resources. No Byzantine consensus, unbounded partition availability or universal latency bound is claimed.

**Counterexamples for future verification:** an old leader with a stale read cache after partition; a new leader with only a digest but no data; session duplicate after checkpoint compaction; joint config election missing one majority; old VM DMA after reattach; `STORED` on two logical nodes sharing one actual failure domain. For each, the service must either return an allowed observation with the promised fault tolerance or explicitly refuse progress.

### Deterministic admission versus node-local failure

Pool-wide quota, snapshot pins and replicated *logical* reservation limits participate in deterministic state-machine decisions. A follower's private ENOSPC, allocator layout or device failure must not make it apply a different short count or errno. It either durably stages the complete entry and acknowledges, or withholds acknowledgment and reports its degraded state. Reserve enough local headroom for the log plus later apply/checkpoint, or stop that voter and repair; a committed logical command is never rolled back just because one follower cannot realize it. The selected reply count is bound to the committed command/result. Thin-provisioned growth outside that envelope is a refusal, not replicated success based on one node's free-space reading.

### Check the selected view before mounting

If the native FUSE holder receives a stop signal while waiting for direct
acquisition, it stops sending acquisition requests and does not attach.
It uses the independent quorum reservation query to look for this
holder's exact grant, then uses the existing authenticated return path
if it finds the grant. An empty or failed query does not prove that an
already-sent acquisition cannot still commit. Report the reservation as
unconfirmed if the query doesn't identify it. A known grant's return
still requires the exact release receipt. Queued handoff and guest
acquisition are unchanged.

After acquiring a writer grant, verify the current view before
attaching to FUSE. If the last serving voter refuses the connection
and two other routes close, native setup can recheck at 250, 1,750,
2,500 and 2,800 ms. The final recheck uses the existing three-second
retry deadline and must confirm a fresh majority. A stop signal during
native setup cancels the read-only view check without waiting for its
reply. If the check fails or is canceled, do not attach; return the
unused grant through the existing authenticated return path. Mounted I/O
and guest startup keep their previous schedule. A dispatched edit is not
canceled by this setup rule.

The clustered FUSE carrier does not have a verified capacity result.
It returns `EOPNOTSUPP` for `STATFS` instead of returning a successful
zero-capacity reply. A writer grant and a verified filesystem view do
not identify how much space the voters can commit. This does not
change local filesystem capacity reporting or edit admission.

### Return a filesystem grant during an election

Namespace removal and writer return have separate owners. Ordinary
operator `umount` removes the mount. When the request loop stops, close
its exact FUSE device without issuing a pathname-based unmount or arming
helper auto-unmount. The mount may remain attached but disconnected.
A mount ID sampled before `umount` is not authority for the later lookup:
a cover can arrive after the check. Holding an exact mount descriptor
throughout service can break ordinary `umount`. Do not rely on either
approach. A stopped carrier may still have an unresolved edit; it may
return only under the same queue and quorum rules as ordinary unmount.

On a native FUSE mount, a stop signal interrupts the quorum wait for a
range read, directory capture or listing, pathname lookup, attribute
query, or ordinary file open. The interrupted request returns `EINTR`
without publishing data, names, attributes, or a handle. Leave the signal
pending so the session stops before dispatching more work. Live listings
still need a fresh majority to serve captured names. Guest operations,
fixed root attributes during pending-edit recovery, and sync-only
directory opens are unchanged. A native write, resize, truncating open,
or rename interrupted during its read-only check returns `EINTR` without
submitting an edit. Stop does not interrupt an admitted edit or change
recovery of a pending outcome. The holder follows the existing session
teardown and exact grant-return path.

If the kernel cancels a queued request after polling reports input,
the stop-aware native device read must return to polling instead of
blocking on an empty queue. This does not cancel any dispatched work.

Native sync confirms any saved edit before checking for a stop signal.
A stop can interrupt the final read-only quorum check with `EINTR`, but
does not undo a confirmed edit or count as a successful sync. Keep the
retry budget shared between confirmation and the final check. Guest
sync does not observe the native stop signal.

At `tidefs/tidefs@c82224dfb`, unmounting a synced writer just after
leader loss left both surviving voters with the old grant. The mount
process tried each route once and exited after 106 ms. Even after the
election the next writer could not mount. The holder had stopped using
the grant, but the voters had no evidence of that.

Keep the queue responsible for retiring the pin. After a normal Linux
FUSE request-loop stop closes its channel, the live holder can retry only
the exact saved edit through the existing bounded confirmation used by
sync. An authenticated success or definitive refusal settles that edit;
otherwise no return can start. Do not send a new operation, reply to the
old caller, or make this an additional sync barrier. A failed session
still uses the existing return gate without this retry. Guest and kernel
teardown do not retry an edit. Pass the idle queue's client, holder,
exact grant and last voter to the same bounded return procedure that
handles an unused grant during handoff. The holder can retry a routing
failure, keep a drained permit across lost replies, and accept a newer
recall only for the same grant, with no regression in term or configuration.
Only an authenticated receipt for that exact return confirms release.

This adds no work to mounted I/O and no new persistent state or wire
format. One holder probes the three voters serially, with 100 ms between
failed rounds and a 24 s budget for the whole return. A prolonged outage
costs additional handshakes and can delay process exit. Concurrent exits
still contend for voter control slots. No background worker survives the
holder. Timeout or process loss can leave a reservation behind or hide a
committed return. A successful Linux `umount` alone says nothing about
the outcome. Never replace the receipt with a timer or an absence check.

Linux FUSE alone can recover without a drain checkpoint. Before
attachment, the holder locks an unpublished state file, binds its
scope, original seed, enrollment key/leaf and exact grant, then syncs
the file and its name. It keeps the lock through FUSE channel closure
and return. The scope's permanent marker prevents another activation.
Recovery on the original node needs both that authenticated binding and
exclusive lock custody. Do not infer this custody from the mount table
or a PID. Trust the original private non-rollback holder directory,
local filesystem lock and persistence semantics, single-process Linux
FUSE channel ownership, and credentials that are not copied to another
owner. No guest, native kernel, or card attachment creates this binding.

Recovery never opens a holder gate. If there is no saved drain, request
the authority's existing committed recall for that grant. Filesystem
apply checks the authority at the edit's own journal position, even for
a request admitted on the old leader. Thus the recall position preserves
the committed prefix and excludes any later old-grant mutation. Only
then may recovery checkpoint and submit the exact return. A later
invocation replays the saved release or renews the same recall. There
is one state-file and directory sync at attachment, none on each edit.
A cut before the binding is durable may still strand an unused grant;
a missing, torn, or foreign binding is never authority.

Cut the leader immediately before unmount. Require a confirmed exit and
exact readback by a different holder on the surviving pair, with no change
to the synced edits. Reject a design that reports success on a lone voter,
frees a pending edit, or needs the old leader to complete a clean return.

### Sync after a filesystem leader disappears

After a successful overwrite a holder can lose the leader before the next
`fsync`. At `602468fde` a single sweep of the three routes failed in
10–11 ms in three mounted trials, before the 420–720 ms election timer.
Waiting for the old leader to respond cannot fix that case. An acknowledged
write is not a fresh barrier and a new election does not resolve an unknown
edit by itself.

If the reply also went missing, the first sync has two jobs. At
`tidefs/tidefs@9398f7003` the pending request failed in 27 ms. The
surviving pair committed a new term after 1.43 seconds. Only a second
sync recovered the original receipt.

Let explicit sync use one election window for both jobs. First resolve
only the pinned request: same grant, sequence, prior root and operands.
A new leader checks its applied history after a majority barrier. If the
request already committed it returns that result. If not, the existing
exact retry rule can still submit it. Accept a decision only after the
sweep completes in budget. A timeout must not clear the pending request
or the size fence. An exact refusal can clear the fence even if the
subsequent read-only barrier fails. Always require that independent
barrier for sync success. Do not retry the original write syscall.

Require transport interruptions on all three routes and connection
closures on at least two distinct routes.
This is a reason to wait, not evidence of a vote. Refused connections alone,
a local gate failure or a malformed reply cannot justify another sweep.
Keep the first sweep of each job unchanged. Stop
rechecking a job on success or when the interruption condition fails.
Schedule the three possible rechecks at 250, 1,750 and 2,500 ms from the
start of the first sweep. Skip a time already passed rather than issuing
back-to-back requests. The deadline for all extra work stays at three
seconds from the same start. Each initial sweep retains its per-route
limits and can consume the whole window. This is not a three-second
limit on the entire sync.

The first recheck covers a short interruption. The [mounted election
trace](../../../validation/clustered-filesystem/README.md#time-from-leader-loss-to-commit)
showed that a recheck at 750 ms could precede even the first vote. Keep
one near the original last check for an ordinary election. Reserve one
for a second election after a split vote, with 500 ms left for replies.
This trades a longer wait on some interrupted calls for a chance to
confirm a late majority. A slow sweep or late wake can still miss it.

This bounds the extra work to nine route calls across both jobs on the
fixed roster. It needs no new worker or protocol change. Failed attempts
contribute no votes. Each sweep checks the pin and uses fresh rounds.
The final barrier checks the grant, root and applied state. The guest
uses the same queue. An
extended election may still fail. Reject the change if the original file
descriptor cannot sync through a prompt election, if one voter can confirm
sync, or if the barrier repeats a mutation or changes grant return.

### Reuse an edit connection after a successful reply

A complete edit reply can arrive after the voter closes its connection.
At `tidefs/tidefs@7e46ccee5`, delaying a successful overwrite reply until
that close let the mount sync the file, but the next overwrite failed
with `EIO`. The mount tried the retired connection and left an edit
pending. Only the leader could accept it.

Start the client's 100 ms reuse window just before sending each edit,
not after receiving its reply. The voter starts its 125 ms idle timer
later, after sending the reply. Assuming clocks advance at the same
rate, more than 25 ms remain before that idle cutoff when the client
chooses to reuse. This does not guarantee delivery of the next frame.
A slow edit may now cost a new handshake even on a healthy connection.
Keep the existing round and age limits. Never retry an unknown edit in
transport. A late valid reply still settles the original request.

Check this on a mount with a fixed leader. Require a fresh connection
for the next overwrite, the same two edits after restart and no grant
leak. Check a lost reply separately. Reject a design that forces a
handshake for every fast write or weakens admission or persistence.

### Reuse an observation connection after a successful reply

The voter starts its 125 ms idle timer after sending a reply. The holder
used to start its 100 ms reuse window after publishing the result. A
reply delayed in transit can reach the mount after the voter closes the
connection. If EOF is also delayed, the next read can spend its entire
route deadline waiting for an answer on that connection. A fresh round
on the same voter then has no time left. Other voters cannot serve a
leader's read.

As for edits, measure reuse from the last send. Keep the existing limit
of 32 observations and two seconds of connection age at reuse. With
clocks advancing at the same rate, the voter cannot have reached its
idle cutoff when the holder chooses to reuse. The next frame can still
arrive late. Keep the existing fresh retry for interrupted reads within
the same deadline. A complete delayed result still needs the ordinary
identity, round, majority, root, data and local writer checks.

This moves a timestamp, without adding storage, work queues or timers.
A slow round can cost another handshake even if the connection is still
open. Extending the voter timeout instead would occupy a worker longer
and still leave the same race. Check two different ranges through one
open descriptor, delivering the first reply after the voter closes and
holding back EOF. Reject reuse of that connection, a failed second read,
a handshake for every fast read or any successful minority read.

### Sync while filesystem followers publish an edit

A mounted `fsync` after a successful write needs a fresh majority and
an applied leader. It does not need every voter to finish publishing its
local copy. At `tidefs/tidefs@348fe7b8a`, `Voter::append` takes the
state machine lock even for an empty filesystem heartbeat. It checks
whether a block replacement retired the sender. The follower holds the
same lock while it writes and syncs member frames. If both followers
stall there, neither can pass the probe to Raft.

For an empty append in the filesystem domain, use the fixed roster.
Genesis must name the three original seats. No later membership entry
or replacement intent is valid. Keep transport authentication, sender
and vote checks and the full Raft call, including log matching and
commit advancement. The leader must still confirm a fresh majority,
apply through the read index and verify the held root. A follower's
reply cannot authorize serving from that follower. Replay still starts
from the committed journal and verified member cursor.

An empty probe brings no new entries. It can still advance the commit
through a suffix already on disk. A slow journal or a busy runtime can
still delay a heartbeat.

Hold both followers inside member publication after they record the
first committed overwrite. Require the original descriptor to sync
before releasing either hold. Reject the change if the leader changes,
a minority can sync, an edit duplicates, or the mirrored cursors and
cold readback disagree. Compare sustained mounted writes without the
holds. This test isolates a lock dependency, not general throughput or
the cause of every intermittent `EIO`.

### Replicate the next overwrite during follower publication

At `tidefs/tidefs@c201cd987`, the first sync passes with both followers
held inside member publication. The next `pwrite` fails with `EIO`.
The leader journals it but cannot commit it. The block retirement check
on data appends waits for the follower's member lock. That wait can
occupy the second voter worker while the first is syncing the member.

Use the same fixed seats as for probes. Keep all entry checks and let
Raft match, persist and commit as usual. On a successful data append,
use the lower of the last index in the request and the leader's commit
index. Delay the reply if more than one replication batch (16 entries)
through that index remains unapplied. Wait asynchronously on Raft's
applied index, not the member lock. A stale observation can delay a
reply, never justify an early one. Don't wait on heartbeats, higher
votes, conflicts or uncommitted entries. Waiting for uncommitted work
could prevent the very reply needed to commit it.
The existing RPC deadline can cancel the wait, not the stored append.
Block replacement and election checks stay unchanged.

OpenRaft 0.9.24 sends the next batch on a replication stream only after
success. With a fixed leader and an already committed stream, the one
outstanding batch can add 16 more entries before the reply gate closes.
That allows up to 32 entries (640 KiB of normal payloads at 20 KiB each)
including the current batch. This is not a bound on the whole journal,
previously uncommitted suffixes that commit together, or a new leader's
inherited work. Empty probes still carry commits. Dropping the lock
without a limit could feed OpenRaft's unbounded apply queue indefinitely.
The window absorbs brief stalls, not sustained disk overload. The leader
still orders edits, checks a fresh majority, and applies before answering
the holder. No new durable state, protocol field or worker is needed.

Hold both followers through a second mounted write and sync. Check
that the journals advance while the member cursors stay behind. Fill
the window and require backpressure, then release both followers. Reject
any duplicate edit, unexpected election, minority success or discrepancy
in the mirrored cursors and cold readback. Compare sustained mounted
writes without the holds and exercise interrupted replies and recovery.

### Check a filesystem edit during a brief follower stall

Before proposing an edit or returning a saved decision, the leader must
confirm a fresh majority and apply through its read index. At
`tidefs/tidefs@8aaf06199`, two insufficient rounds end this check even
when most of its two seconds remain. The next route is a follower. The
mount cannot infer whether the leader proposed the edit from a closed
connection. Retrying the write in the holder could hide a lost reply.

Use at most four rounds for edit admission. Only `QuorumNotEnough`
permits another round. Between rounds, yield the probe lock to other
work. Keep the edit lock and data permit. Count each 50 ms pause and
round against the original two-second deadline. Do not retry an append
or combine answers from different rounds. A follower, a rejected request
or an expired check cannot authorize the edit. The healthy path still
needs one check. Control, inode and sync checks stay unchanged.

Four probes at the longest heartbeat interval plus three pauses budget
750 ms for those steps. Scheduling, waiting for the probe lock and
applying the log can take longer. A sustained outage holds an edit slot
longer than before. A prototype that rechecked until the deadline
without a round limit committed one write whose reply timed out. The
journals alone cannot explain the delay. The round limit bounds work,
not the time left to replicate or answer the holder.

Pause both followers after the mounted inode check but before the leader
receives the edit. Keep them stopped past two normal probe intervals.
Reject the change if a minority proposes the edit, if a brief stall still
costs the original write under a stable leader, or if restart reveals a
missing or duplicate edit. Check lost replies and sustained overwrites
separately. A process pause does not identify the cause of earlier `EIO`.

### Overwrite after a filesystem leader disappears

The FUSE writer needs a fresh inode size before it can tell whether a
lost reply would leave the kernel with a stale EOF. At `8d19be61f`,
stopping the leader just before `pwrite` caused the inode check to fail
before the pair could elect a successor. No edit was submitted.

Use the sync barrier's recheck condition for this zero-byte inode
observation, with one additional recheck for repeated split votes.
Keep the 250, 1,750 and 2,500 ms checks. If all sweeps still report
transport interruptions with at least two closed routes, start one last
check at 4,000 ms and accept an extra result only before 4,500 ms.
The earlier schedule exhausted its last check before the surviving
voters committed new terms at 2.981 and 3.719 seconds. A sustained outage
can now spend one more sweep, at most three route calls, on the serial
mount. The initial sweep retains its limits; the later deadline covers
only the extra observation work, not the edit. Do not extend the wait
for sync, pathname lookup, directory listings, file attributes or data reads.

Check the original inode, writer pin and selected root on
each sweep. Accept only the final matching file result. Missing inodes,
unresolved edits and invalid handles cannot start an overwrite. Perform
the size comparison and submit the edit once, outside the wait. The
existing exact-request rule still applies if the leader disappears
*during* the edit. Do not retry an uncertain mutation as a new write.

The healthy write still needs one observation and one edit. An election
can delay other calls on this serial mount. Reject the change if the
surviving journals do not contain exactly the original edit and the one
new overwrite, if the retained descriptor changes identity or bytes, or
if a lone voter admits a write.

### Resize an open file after leader loss

At `tidefs/tidefs@8706b013f`, `ftruncate` on the clustered mount has
the same need for a fresh inode as `pwrite`, but `resize_file` tries
only one sweep. If the leader stops just before the call, both survivors
can close without an answer while they elect a successor. Neither the
kernel's old size nor two closed connections can authorize a resize.

Use the overwrite's bounded election wait for the zero-byte inode read
in `resize_file`, including when the same helper serves `O_TRUNC`.
Return the verified inode, size and link count to build the attribute
reply. Keep the handle and size fence checks before the read. An equal
length needs no edit; submit a changed length once, after the read.
Never retry the whole syscall: a failed edit can already be committed.
The pending request, exact sync recovery and remount rule stay the same.

This costs one observation on a healthy mount, with no second read or
new cache. Up to three rechecks can delay other calls on this serial
mount. They use the existing deadline and require the same evidence of
interruption as overwrite. Ordinary lookup, open and getattr can still
fail before reaching resize. Compare the first `ftruncate` through a
leader cut with the same cut before the change. Reject success before a
new term commits, a lost or duplicate edit, a changed inode, nonzero
extension bytes or any successful truncate in a minority. Check the
same history after cold restart and exercise lost resize replies.

### Read an open file after leader loss

At `tidefs/tidefs@622ede685`, the first mounted `pread` after stopping
the leader returned `EIO` in 40 ms. Both survivors still recorded the
old term. By 1.470 seconds they had committed a new term. The same
descriptor then returned the acknowledged overwrite.

For a nonempty FUSE read, use the [bounded wait for sync](#sync-after-a-filesystem-leader-disappears)
only when the preferred voter refuses the connection and both other
routes close without answering. Require that pattern again before each
recheck. It suggests that the last voter to serve the holder has stopped.
It does not establish a new leader. Three closed connections alone can
also mean a broken relay. Keep the existing single sweep in that case,
including after a partial reply and three failed TLS handshakes.

Repeat only the same inode, offset and count on the pinned root. Discard
incomplete replies. Each attempt still needs an open writer, a fresh
majority and a matching verified reply. Do not retry pending edits or
serve cached bytes. Guest requests and edits keep their waits.

A healthy read still takes one observation. Up to nine extra route calls
can delay other calls on this serial mount. A slow route or long election
can still exhaust the wait. Reject a short or stale range, success before
the new term commits, a read from a minority or a new journal command.
Compare the first read through the same cut, normal reads and recovery
on the original descriptor. Check cold readback and grant return.

### Look up a name after leader loss

For mounted FUSE lookups and the root attribute check Linux can request
before pathname traversal, use the same bounded wait as a range read when
the previously serving voter refuses a connection and both other routes
close. Send the same name and pinned root on each sweep. Only a complete
reply from a verified majority can resolve a name or confirm its absence.
Exhaustion returns `EIO`, not `ENOENT`. The pending-edit gate still prevents
any lookup that would ignore an unresolved mutation. The fixed root
attributes remain available for recovery sync when an edit is pending.
Do not retry an edit.

A healthy lookup uses one observation as before, and a broken stream
alone does not qualify for the wait. Directory captures and guest lookups
are unchanged. Check both name results
against the new term and require `EIO` for both on a lone voter.

### List a retained directory after leader loss

On `READDIR` with a live captured handle, check the selected view before
using its names and offsets. Use the same bounded wait as the mounted
root check: a refusal at the last serving voter and two closed routes
can qualify a failed sweep. The final sweep still needs a fresh majority.
Do not rebuild the capture or substitute the current namespace after a
rename. A sync-only handle or unresolved edit cannot serve names.

### Capture a directory after leader loss

If the leader stops after the kernel sends `OPENDIR`, use the same
bounded wait for the directory observation. The final sweep must
verify the current names before the holder publishes the capture.
Do not substitute rows from an older handle. A lone voter cannot
create a capture. If an edit is pending, the mount can still open a
sync-only handle without observing names or retrying the edit.

### Report file attributes after leader loss

If the formerly serving voter refuses a connection and both other routes
close, `GETATTR` for a file can use the bounded election wait. Retry only
the same zero-length inode observation. The final quorum must verify the
inode and its attributes; neither a transport failure nor a pending edit
can supply a size.

### Open an existing file after leader loss

For `OPEN` without `O_TRUNC`, use the same zero-length inode observation
as file `GETATTR`. The kernel may have finished its path and permission
checks before the leader stopped. A verified inode is still required
before publishing a handle. A failed observation leaves no handle or
edit; a verified miss returns `ENOENT`. The bounded wait does not let a
minority succeed. `O_TRUNC` still follows the separate resize path.

After a committed resize, stop the leader immediately before `fstat`.
Require the original descriptor to report the new size on the first call
after a new term commits. A lone voter must return `EIO`.

### Read an inode from the verified filesystem

At `tidefs/tidefs@867752e37`, 64 mounted reads of 442 bytes issued 1,472
member reads for 6,553,600 bytes. The voter walks both retained roots,
decodes the selected manifest, names and inode table again to compute the
logical root, then reads those three frames and the requested payload
again for the reply. A warm TLS connection does not remove this work.

Keep the fresh quorum, grant and applied cursor checks and the entire
retained-root walk. For an inode request, use only the table and names
that this walk just decoded for its selected root. Require the exact
enrollment. While hashing the file bytes in inode order, copy only the
requested range, at most one frame. Return neither a hit nor a miss
until every frame passes and the final digest matches the selected
cursor. Drop the result on any error. Do not retain it across calls,
change the digest input or make a prior check stand in for a new one.

Reject this change if an unreadable sibling permits a reply, if a
minority serves the open file, or if the same mounted workload does not
remove the seven redundant reads. Check timing without the tracer. Fewer
member calls do not establish lower latency: a quorum round trip and a
scan of the whole bounded namespace still precede each reply. A larger
namespace needs a different verification unit, not a longer-lived cache.

### Look up a name during filesystem verification

The canonical namespace limits each name to 255 bytes. At
`tidefs/tidefs@dd07b4910` a 256-byte lookup failed in the request encoder
and the mount reported `EIO` on a healthy quorum. Check the component
length at the FUSE boundary before submitting a lookup or a rename.
Return `ENAMETOOLONG` for either overlong operand. This checks only
the byte count. It cannot establish that a name exists or is missing.
At 255 bytes a lookup still needs the same verified view as a shorter
name. The wire format and on-disk limit do not change.

At `tidefs/tidefs@c7ca67e09`, a mounted `stat` with 13 other files
cost 121 member reads for an existing name and 92 for a missing one.
These counts cover all requests Linux made for each call. The voter
verified the retained roots, read the selected filesystem again to
check its digest, then reopened the directory for the name probe.

Use the inode read's verification pass for the name probe. Resolve the
name in the selected names leaf of this request. The inode decoder has
already checked the links in both directions. For a hit, capture the
inode number, verified payload length and link count with a zero-length
range. For a miss, select no inode. In both cases, finish hashing all
selected payloads, compare the enrolled cursor and check every other
retained data placement before replying. No pending edit, minority or
verification failure can yield even a negative lookup.

This saves member calls without a longer grant, an extra cache or a
change to recovery. It does not remove a quorum round or the linear cost
of hashing the namespace. Reject the change if it changes a link count,
serves a hit or miss despite damage to a sibling or a predecessor, or
fails to reduce member reads for both `stat` cases. Measure latency
without the tracer. A faster syscall here would not qualify the cluster
against CephFS.

### Check each retained payload once

At `tidefs/tidefs@cd40b38ac`, reading a 442-byte file on a clustered
mount cost 16 member reads when the file was alone and 42 with 13 other
files. Each additional inode cost two 4 KiB reads. The retained-root walk
verified its frame, then the logical-root check verified it again.

For a voter inode request, keep placement checks in the walk but defer
payload verification until the walk has identified the selected table.
The table alone is insufficient: an overwrite can leave a different
frame for the same inode in the preceding root. Use the existing map of
retained placements as a checklist private to this read. After the
logical-root check, remove only the exact placements that fed the hash.
Verify every remaining data frame before returning a hit or miss. No
partial result may reach a caller or supply an allocator mark. Other
walks keep their existing verification and allocation rules.

This changes neither the storage format nor the peer protocol. It avoids
a second pass over selected bytes without caching file contents or
trusting a previous observation. A failure at either stage must refuse
the read. Check damage in the selected and preceding versions and loss
of quorum. Reject the design if each additional unrelated file still
costs two reads or if handback changes its contents. Compare untraced
latencies separately. This still reads data proportional to the retained
namespace, including on slow storage. The same quorum and serial owner
still limit concurrency. Extending beyond this bounded profile would
require a different authentication and recovery contract.

### Verify listings and barriers in one pass per observation

At `tidefs/tidefs@10292c34c`, a fresh listing of 14 files took 227
member reads. A clean file `fsync` took 45. Each barrier checked the
retained roots and then read the selected metadata and payloads again
for the logical digest. A directory open also reread the names.

Use the same [split verification](#check-each-retained-payload-once)
for every voter observation. A barrier needs no file result. For a
directory open, move the ordered names out of the verified view only
after the digest and remaining retained frames pass. Neither path keeps
a view across requests. File and directory sync still require a fresh
majority after any pending edit resolves. A captured directory still
needs fresh authority for each page. Allocator marks, takeover and
publication keep their own checks.

An opt-in voter diagnostic distinguishes failure of the fresh quorum
check from rejection of the local view after that check. Report the
operation kind, voter slot, round number, and error kind, without file
operands or peer error text. Keep the existing wire result and retry
rules. The absence of a diagnostic does not establish success.

Reject this change if damage to a current or preceding frame permits
success, if a minority serves a page or completes sync, or if an open
directory changes after rename. Count reads per mounted call and time
separate runs. Each extra inode must cost one member read per barrier,
not two. Several observations can still precede one listing. This does
not address round-trip cost or the linear cost of checking all files.

### Check two rename names without sending a directory

Before a new mounted rename, read both name bindings from the same
verified, selected namespace. Return two inode numbers, using zero for
absence. The holder distinguishes a missing source, two names for the
same inode, a different occupied target, and a vacant target. It submits
an edit only for the last case. A retry of a pending edit uses its exact
saved request, not the current names.

Use a distinct observation opcode and result tag. Validate both names,
their boundaries, the round and the request digest. A peer that does not
understand this observation cannot authorize a rename. Keep the existing
record and membership formats, `READDIR` carrier and edit admission.
This changes reply size and decoding work, not the verification walk or
the number of quorum checks.

### Check rename operands after leader loss

If the kernel has already sent `RENAME`, the mounted operand check can
still meet a just-stopped leader. Use the bounded mounted wait for the
same two names. Only the final verified pair can authorize a new edit.
Keep a verified miss, an alias, and a distinct occupied target separate.
Do not retry the whole syscall or spend an operation ID during this
wait. Submission and exact recovery of a pending edit are unchanged.

### Plan a byte edit from the verified files

At `tidefs/tidefs@4854cc634`, 24 mounted overwrites with `fsync`
issued 6,774 member reads across the three voters for one file and
14,886 with 13 siblings. Admission and committed apply each verified
all retained payloads, then read the selected files again for the
current digest and again for the proposed digest.

Keep admission and apply independent. Within each, use the retained
walk's selected names and inode table. Hash the current files in inode
order. At the target, copy the digest state before adding that inode.
Feed the old row to the original and the edited row to the copy. Feed
every later verified row to both. This uses one extra digest state and
at most one frame of replacement bytes, not a second copy of the
namespace. An early target still costs two hashes of most payloads.

Require the current digest to match the enrolled cursor and verify all
other retained placements before returning a plan or an edit error.
Never pass a plan across quorum commitment. Apply must repeat the check
and match the committed successor before publication. This does not
change reservations, the six-frame charge, publication, readback or
recovery. Reusing the earlier plan would miss intervening damage.

Reject the change if the candidate differs from a separate digest, if
corruption in either retained version allows an edit, or if the same
mounted workload does not reduce reads at both directory sizes. Check
cold handback, refusal and resize. Compare timings without tracing:
quorum, media flushes and the remaining full walks can dominate.

### Verify each side of publication separately

After planning, every applying voter checks the old root before it
stages an edit and reads back the new root before it acknowledges the
edit. At `tidefs/tidefs@147f319fe`, each check read the retained data,
then reread the selected files for their logical digest. Use the same
[single pass](#check-each-retained-payload-once) as a voter barrier
for each check. Do not share either result with another check.

Before staging, require the current enrollment, held root, frontier and
permission to rotate. After publication, require the successor enrollment,
exact published stamp and both copies. Failure still fences the owner.
A newly overwritten file can verify while its predecessor is corrupt.
The readback must reject that case even when the new digest matches.
Offline inspection, reservation and takeover keep their own walks.

Reject the change if it accepts stale state, acknowledges a damaged
retained frame or fails to reduce member reads for synced overwrites
with and without siblings. Check rename and restart too. The change
needs no persistent cache or new recovery state. It still costs a full
retained scan on each side of each voter's serialized publication.

### Truncate to the current length

At `tidefs/tidefs@ba4604aab`, the clustered FUSE adapter checked the
length and still proposed a resize when the file already had that length.
On a full member, `ftruncate` to 442 bytes on a 442-byte file returned
`ENOSPC`. Opening an empty file with `O_TRUNC` spent another edit.

Use the fresh inode observation as the completion point for this case.
The flat mount has fixed timestamps and permissions. There is no other
attribute to change. The serial writer checks its size fence, grant,
majority and selected root before comparing lengths. The voter verifies
the logical root against the file bytes even for a zero-byte observation.
Never use the kernel's cached length or a prior lookup.

This still costs a quorum read and root verification, but no operation
ID, log entry, member space or replay work. A lost reply leaves nothing
to resolve. A different length still needs a committed edit. So does a
write of identical bytes. Do not change how voters replay old resizes.
Reject this rule if a minority, pending write or fenced mount can confirm
the length, or if the [mounted capacity test](../../../validation/clustered-filesystem/README.md#low-capacity-fuse)
changes the journal or member bytes for a same-length truncate. Revisit
the rule if the mount starts recording truncate times or mode changes.

### Separate repeated filesystem elections

At `tidefs/tidefs@7a9d9abbf`, two survivors can keep voting for themselves
until the holder runs out of observations. OpenRaft 0.9.24 draws a timeout
once per engine, not once per term. It checks expiry on a tick every
`heartbeat_interval * 3 / 2` ms. A committed vote adds a 720 ms lease.
After a split, each candidate has just updated its vote on a tick. With
equal logs and no intervening vote update, the next attempt falls on the
first tick at or past its timeout. For example, voters 1 and 2 can repeat
at 750 and 720 ms. A difference of 30 ms can disappear while a voter
persists its vote and opens a new TLS connection.

For filesystem voters only, separate the possible repeat intervals. Keep
the common lease and the 720 ms exclusive upper bound. Leave control
and block voters alone. The holder does not trigger an election or
extend a submitted edit's deadline. The [pre-edit observation](#overwrite-after-a-filesystem-leader-disappears)
can make one more check through repeated split votes.

| Slot | Heartbeat (ms) | Minimum timeout (ms) | Tick (ms) | Repeat after a split (ms) |
| --- | ---: | ---: | ---: | --- |
| 1 | 100 | 420 | 150 | 450, 600, 750 |
| 2 | 138 | 660 | 207 | 828 |
| 3 | 150 | 500 | 225 | 675, 900 |

[QuorumCut.v](../../../proofs/cluster-delegation/QuorumCut.v) checks a
minimum 72 ms gap between **intervals** for distinct slots under exact
ticks. Initial phases, scheduling delays, slower storage and different
log tips can still change the order or cause another split. No timer
supplies a vote. Every read still needs a fresh applied majority.

The tradeoff is a potentially later first vote and longer RPC timeouts
on slots 2 and 3. OpenRaft also uses the heartbeat interval for replication
and read probes, and the minimum timeout for vote requests. Compare the
[first mounted write](../../../validation/clustered-filesystem/README.md#time-from-leader-loss-to-commit)
with the old settings. Check the first sync separately. Reconsider the
change if repeated splits still cost the first call, if later first votes
replace those failures, or if a minority serves a request. Check the
journal history, cold readback and grant return, not just election time.

### Diagnose a failed mounted write

Two `pwrite` calls can leave identical published journals but different
recovery obligations. At `6dd95399e` a failed inode observation stops
before submission. A lost edit reply leaves the original request pending,
even if no voter has published it. A later sync can complete that request.
The last voter contacted need not explain why the preferred route failed.

Keep the first write `EIO` at the inode check or edit step per mount.
Record the step, whether an edit was pending then, and the first failed
voter slot and error kind if available. Do not retain error text or file
operands. A second write blocked by an existing pending edit is not a new
failure to submit. A confirmed `ENOSPC` is not an unknown outcome.

An edit can fail with `UnexpectedEof` on a new connection or one that
the voter already closed while idle. Record the phase of the first
failed route with its slot and error kind: preparation, connection,
send, reply or decision check. For send and reply, distinguish the
first request on the stream from reuse. A timeout reports the phase
in progress, not the last phase completed. None of these observations
establishes whether the voter received or committed a request. Check a
withheld reply through timeout and after recovery on the original mount.

Report once on standard error after the kernel session and grant-return
attempt. Logging inside a FUSE callback could stall sync on a full pipe.
This costs constant memory and no new messages or worker. A killed holder
can lose the report. It neither decides the write nor describes current
ownership. Reject the change if the mounted journal cuts disagree with
the recorded step, a later error masks it, or reporting changes errno,
exact retry, grant return or the exit status.

### Keep unsent edits out of sync recovery

At `tidefs/tidefs@8e9a2d3dc`, the writer saved a pending request before
opening an edit connection. After all three connections failed, the
mounted `pwrite` returned `EIO`. The next `fsync` sent that request for
the first time and extended the file with the failed write's bytes.

Keep the new operands borrowed while preparing the request, connecting
and allocating the RPC round. Immediately before the first frame send,
record the exact grant-relative sequence, prior root and owned operands
in the attachment. No await separates that step from starting the send.
If the future ends earlier, there is nothing to retry. The sequence,
root and file size fence stay unchanged. Sync still needs a fresh barrier.

A send can fail after delivering bytes. Keep the saved request on any
such failure, cancellation or lost reply. Subsequent connection failures
must not erase it. Do not infer this from an error kind, diagnostic text
or the first failed route. Only an exact decision can advance the
sequence or settle the request. This applies to every queued filesystem
edit, including rename and resize. Direct RPC callers retain responsibility
for their own retries.

The queue keeps at most one copy and no longer needs it on a failed
connection sweep. No new round trip, wire field, worker or durable state
is needed. Cut every edit connection before it reaches a voter and
check the same bytes and journals after sync. Require an independent
write on the original descriptor and cold recovery by another holder.
Also lose a committed reply and cut every subsequent connection. Reject
any early read, missing pending request or second publication on retry.

### Recover an edit without a surviving descriptor

At `tidefs/tidefs@e957e19b5`, losing the committed reply to `open` with
`O_TRUNC` left no new descriptor. The writer could resolve the request
by syncing an existing file or directory. With neither, even opening the
mount root failed. The Linux 7.4-rc6 trace showed `GETATTR` failing before
`OPENDIR`. Retrying the edit during that attribute check could submit an
edit on behalf of an unrelated lookup. Unmount must not do that either.

While the queue is pending, let Linux get **only the fixed mount-root
attributes** and open the root for sync. These permissions, owner, size,
link count and timestamps come from the attachment, not the selected
member. This exception depends on that distinction: do not extend it to
mutable attributes. Keep default permission checks and the zero TTL.
Neither `stat` on the mount root nor a successful directory open proves
that any voter is available.

The handle has no directory capture. It can never return names, even
when another caller has resolved the edit. Reopen for listing. File
opens, file reads, and directory pages on existing handles still fail
while pending. Only explicit sync uses the existing exact retry and
fresh barrier. The caller must still check the outcome and remount if
the kernel may have missed a size change. Closing the handle does not
settle anything. No recovery is possible this way after the holder exits.

Use the existing limits of 64 directories and 4,096 total handles; a full
table requires closing a handle first. No additional RPC, row storage,
worker or on-disk change is needed. A healthy directory open still takes
a fresh capture. Compare with the retained-directory case on a real
three-voter mount. Reject if a fresh handle cannot recover the same
edit, a minority can confirm sync, a page leaks, opening or closing a
handle retries the edit, or a duplicate log entry or publication appears.

### Explain a blocked return at unmount

After a lost rename reply the stopped mount reported only `operation
would block`. The queue still held the grant. Closing the last handle
and restarting the voters did not let a second writer acquire it.

When the stopped queue still has a pending edit, keep `WouldBlock` and
report the operation kind and that the writer grant was not returned.
Use only the pending variant, never the first write error or the edit
operands. Do not retry at close or unmount. An idle queue still requires
a committed receipt for a successful return. A failed return attempt
must not claim an edit was pending.

Check the final command error and the actual journal and member state
after losing the reply. Reject the change if it leaks names or data,
starts a return, changes the exit status or reports an already resolved
edit as pending. The diagnostic adds no work to live requests.

### Report a size fence at unmount

A successful `fsync` can settle a resize without repairing the file size
that Linux uses to place an append. A mount that still blocks mutations
at shutdown needs a separate diagnostic. The first write error cannot
supply it: a truncate need not involve a write call, and a later exact
refusal can clear the fence.

Read the existing fence and pending request after the FUSE session stops,
before consuming the queue. If the fence remains and the request is still
pending, report that the size change is unresolved and blocks grant
return. Otherwise a remaining fence means that future writes need a new
mount. Neither message establishes that another writer can acquire the
grant. A committed refusal that cleared the fence needs no size warning.

Keep the first write error separate. Emit both messages, when present,
after the return attempt so a blocked log cannot hold up an edit, sync,
or handoff. This needs no new operation, timer, or per-handle state.
Reject the change if the diagnostic affects an errno or exit status,
changes the grant decision, or survives a proven refusal of that edit.

### Reserve replay space for clustered filesystem edits

**Fresh admission.** Each append-only voter offers a lifetime limit net
of two interruptions. At bootstrap, slot 1 asks slots 2 and 3 for their
journal identities and limits over the authenticated peer connections.
The request body must be exactly `TFSRSV03`. Earlier peers require an
empty request or `TFSRSV02`. Neither checked the reclaimable peak. A
mixed bootstrap must fail before genesis.

Each voter derives its offer from the verified seed and exclusive custody
of the entire append arena. The durable enrollment already excludes other
writers. No renewal or new per-edit message is needed. Bootstrap requires
all three answers. It records the three distinct journal identities and
limits in slot order in the existing membership entry. Each slot checks
its descriptor before accepting genesis and checks its journal identity
on reopen. Block and control membership do not carry these fields.
Reopening uses the recorded limits without changing them. Do not infer a
reserve on old journals or mix software revisions after bootstrap.

[Admission](../../../crates/tidefs-pool-log/src/filesystem_apply.rs)
checks the leader's current space and the smallest remaining limit.
The committed prefix charges the first successful result only. A rename
that removes the last link to the displaced inode carries a distinct tag
because its batch includes the inode table. The applying member verifies
that cost before publication. This lets a new leader recover the charge
without reopening old namespace trees or polling an offline voter. A
refusal records the exact request and consumes no member space.

**Stop between edits.** A verified append-only voter can keep unused
credit across a stop between completed edits. The [store](../../../crates/tidefs-pool-log/src/disk.rs)
persists the committed index before OpenRaft dispatches apply. Only a
first successful edit in that prefix can start a member append, including
the allocator write during takeover. The member selects the cursor and
the frontier beyond every submitted frame together. A stop before that
selection therefore leaves a successful edit in the durable suffix.
Control records, refused edits and retries cannot hide that edit.

At the end of local replay, before Raft starts, check that the original
selection already covered every successful edit. Require the exact cursor,
a nonempty history, both root copies and two matching limits. Only this
case may start at the selected frontier inside the window. An edit that
arrives later from another voter cannot have issued local I/O before the
stop. Use the same start for the admission quote and the eventual takeover.
No seal moves backward. Do not infer completion from an unchanged namespace
root, a zero sector, or the cursor of a partially replayed log.

This relies on exclusive custody, durable commit before apply, and no
rollback of the journal or both stable copies. If a member must replay
an edit locally, it starts beyond the greatest intact seal as before.
One damaged seal or a root needing repair also precludes resuming credit
on that open. No media scan or per-edit round trip is required.

**Known suffix at restart.** Before the first append-only publication,
cover all locally committed edits after the verified cursor. Use the same
exclusive takeover quote as admission, including any lost window and the
replacement allocator. If even the largest edit at every remaining journal
position fits, continue directly. Otherwise project the bounded batches
without writing the member. Subtract the cumulative charge at the cursor
(zero before genesis) from the charge after projection. The projection
rebuilds the counter from successful first decisions, including equal-root
edits. Admission and apply check the same sum against the enrollment limit.
The counter costs one extra word per projection and no journal bytes.
A zero charge needs no allocator. Reject a shortfall before writing anything.

For an admitted tight suffix reread just that suffix in bounded batches.
Publish only the original successful positions, checking the recorded digest
against the projection. Check the final member cursor before service. No
second authority table, unbounded payload buffer or new steady-state I/O is
needed. The log and member stay locked throughout. This covers the
[uninterrupted remainder](../../../docs/design/pool-writeback-and-reuse.md#reserve-space-for-repeated-cuts-during-replay)
at this open, not another crash, edits yet to arrive from a peer, or a
reclaimable member whose peak depends on which frames can be reused.

**Repeated cuts at one edit.** When append-only takeover skips an
abandoned reservation, the next refill covers just one allocator and
the first edit. Recovery already has the exact charge before issuing
either write. Once this edit selects its root, the frontier meets the
new seal. A later refill can again amortize the two syncs over 32 frames.
Resuming between completed edits and reclaiming marked slots are unchanged.

For an edit costing `d` frames, a cut during this retry can therefore
strand at most `1 + d` more frames above the old limit. Even if the new
allocator was selected, the remaining frames may have been submitted, so
skip the whole reservation on the next attempt. With `k` retries cut at
this same edit, `(k + 1) * (1 + d)` frames beyond the first abandoned
window cover these attempts and one success. Add the rest of the pending
suffix separately. This does not price the first loss of a normal window
or cuts at later edits. No new credit is granted at election or on retry.

**Cuts at different edits.** A refill can fall in the middle of a batch.
At `554fe7415`, a six-frame edit with two frames left could submit two,
then seal 32 more. A cut before selecting the new catalog would strand
34, not 32. The worst split strands 37. Instead, measure the 32 frames
from the selected frontier at the **start** of each append-only batch.
Keep issuing the old credit first. Refill only when needed and never move
a seal backward. Reclaimable batches may mix reused and new positions;
they keep the original offset-based policy.

This keeps a cut within one window of the last selection even across a
refill. Charge at most 32 abandoned frames plus one replacement allocator
per interruption. A retry of that edit can itself lose at most the
allocator and the edit. A cut after selection does not repeat the edit.
Consequently the full logical suffix plus `33 * k` frames suffices for
`k` interruptions from a fresh verified start, assuming the same exclusive
custody, seal and journal guarantees as above. This bound does not cover
historic losses.

Reject the bound if two cuts at different overwrites exhaust a raw voter
with exactly that much space. Check the original committed records after
both cuts and mounted readback after restart. Compare synced overwrites
against the old refill policy: a stream of six-frame edits now refills
every five edits rather than every 32 frames. This trades two extra sector
syncs per 80 edits for ten fewer frames of worst-case two-cut reserve;
it does not add a fence to every edit or a network round trip.

**Pricing at enrollment.** With `F` available frames after the initial
cursor, a general history can spend `F - 66` on successful edits. The
reserve is 264 KiB per append voter, not per write. A smaller member may
still fund one edit. The first loss costs at most 32. The interrupted retry
and its successful replacement cost at most `1 + d` each. If the first
cut did not advance either seal, the next attempt can still lose the full
window, but only once. Cap this second offer at six frames. Every edit
costs at least five, so two successes cannot fit on the single-edit offer.

Use the greater of the two offers, with subtraction saturating at zero:

```text
max(F - 66, min(6, floor((F - 34) / 2)))
```

With 43 free frames even the cheapest edit must be refused. This rule
admits a five-frame rename at 44, an overwrite at 46 and seven overwrites
at 108. It is conservative for many short histories. A smaller
limit than the next charge yields a committed refusal, not an edit.
Charge only first successes against the smallest offer. The two cuts
are a lifetime budget per member, not restored by election, handback or
successful replay. The guarantee concerns append space only. It assumes
intact devices, ordered persistence, no other consumption and separate
space for the journal and control decisions. It does not cover unlimited
stops that strand credit, loss of a device or independent damage to seals.

**Peak space on reclaimable voters.** At `25cc60af0`, a one-file voter
with an 18-frame arena advertised unlimited capacity. Its peers synced
three writes while it was down. Even a cold reopen after the first edit
could not apply the remaining two in one run. Restarting between edits
can retire a predecessor, but requiring a restart for each write is not
recovery. Conversely, a 19-frame leader refused its second write: it
counted neither three reusable slots nor three append slots as enough.

For this flat profile let `L` be the size of the selected seed graph:
three Pool leaves, the filesystem manifest, names and inode table, and
one data frame per distinct inode. A hard link adds no frame. No voter
operation creates an inode, adds a dataset or pins an old placement.
Overwrites and resizes replace one data frame. Replacement rename may
drop one. Every selected graph therefore fits in `L`. Adding its successor
keeps at most `L + d` distinct frames live, where `d` is the successor's
five- or six-frame batch. Count both views before reusing a slot.

* Require at least `L + 7` frames below the initial frontier to promise
  any edit. The frontier never retreats. Even with `L + 6` marked, a
  takeover that must skip to the end of the arena can place its allocator
  in one unmarked prefix slot. Otherwise it can append the allocator or
  carry the old one. At enrollment the predecessor differs only in the
  lifecycle and allocator. A cold edit follows takeover, which keeps just
  the selected graph and at most one new allocator live. This also covers a
  cut before selecting the next edit. Repair the retained root pairs before
  reusing any slot. Never count the abandoned interval for the allocator.
* With `L + 12` arena frames, both retained views and another maximum
  edit fit. The voter needs no lifetime limit. Below that threshold offer
  the arena size minus `L` as a finite cumulative limit. This covers any
  adjacent pair of admitted edits. On a one-file member 18 frames allow
  an overwrite and a plain rename, but not two overwrites. This conservative
  limit avoids an extra synced root rotation under pressure. No election
  restores it. Only a new proof of capacity can justify renewal.
* A warm leader counts holes below its frontier and unused tail frames
  together, just as the batch allocator does. On takeover the new frontier
  incorporates skipped space before the edit can use it. Earlier journal
  entries still carry their recorded limits. This bound depends on the
  current edit set and two retained roots, not just the reclaimable format.

Reject this rule if the 18-frame case admits a second overwrite, cannot
replay the cheaper rename, or the 19-frame case fails 96 synced writes
through follower catch-up and leader loss. Check a cut before selection
on a voter reusing slots. Bootstrap reads the inode count from the verified
catalog; no new walk or message is needed on the normal edit path.

#### Keep the append-only limit fixed

Do not add a three-voter renewal round to recover unused append space.
Under the [current price](../../../crates/tidefs-local-member/src/filesystem_window.rs),
a limiting voter must catch up before it can fund even one edit beyond
its original limit. Each such edit would need another round. A partition
can prevent the next round. Even with all voters online, every voter would
have to persist a promise for the sake of one edit.

Let `F` be the original free frames, `A` the charge already applied here
and `R` the frames still available from a verified cold start. Even with
no losses, `A + R` cannot exceed `F`. Reapplying the general reserve of
66 frames therefore cannot improve the original offer. Only the single-edit
price can help. Let `D` include **both** the missed edits and the proposed
edit. For a charge `A + D` beyond the original limit, `append_renewal_gain`
requires `D <= 6` and `R >= 34 + 2D`. One missed edit and a new one need
at least ten frames.

In the [108-frame case](../../../validation/clustered-filesystem/README.md#follower-replay-capacity),
seven overwrites cost 42. A voter at six overwrites could still offer only
42 even with 72 frames free. At seven, with 66 free, it could offer 48.
That's a model result, not an eighth write on the mount. Across any number
of renewals, `append_renewal_total` bounds the extra charge **plus** space
lost before the last offer by 27 frames whenever the charge increases
past the original limit. The offer must reserve at least 39 frames for
recovery beyond the cost of the edit. One abandoned 32-frame window
already rules out a gain.

These bounds assume the same arena, edit sizes and protection against two
interruptions. Revisit the choice if those change or a reclaimable member
can demonstrate a sustained benefit. They do not authorize a new offer
from warm space or reset the lifetime interruption budget.

#### Replacing a replay limit

**Design only.** A returning follower may have room for more writes, but
the leader must first account for writes the follower missed. At
`tidefs/tidefs@7072fa272`, [filesystem membership](../../../crates/tidefs-pool-log/src/lib.rs)
is valid only at genesis. The [machine](../../../crates/tidefs-pool-log/src/machine.rs)
initializes `remaining` there. Its `suffix_charge` subtracts the ending
balance from the starting balance. That works only with a fixed limit.
For example, start with 6 frames left, spend 6, then raise the limit by 6.
Subtracting balances now says the offline voter needs **zero** frames.

Keep the single ordered Pool log. Do not replay genesis or treat a vote
as a reservation. Cold replay now uses cumulative charges independently
of the fixed limit. A future replacement must change neither the charge
nor the successful edit cursor. Reconstruct both from committed entries
on leader change. Use checked arithmetic and reject overflow.

Select all three offers in one committed record. Bind each to the Pool,
dataset, roster slot, member, original journal, previous renewal generation
and exact applied cursor digest. Persist the reservation before offering
it. Keep it valid through a lost reply, an election and offline replay.
One generation can select only one set of offers. A stale report cannot
replace a later generation. No physical addresses cross members.

At selection, verify each applied cursor against the successful edit
prefix, including equal-root overwrites. Add its prefix charge to its
net reservation. Reject the entire replacement if any resulting ceiling
is below the charge already committed. Keep the prior limits on failure.
For example, a voter that applied 30 frames and can guarantee another 12
offers 42. With 36 already charged, the next six fit. A second six do not,
even if that voter stays offline after offering. Adding 12 to the leader's
36 instead would promise six frames twice.

* Reserve against the **cold** path. Exclude both retained graphs, the sealed
  append window that restart can abandon, takeover and replay scratch. Keep
  journal and control space separate so a refusal and a grant return can
  still commit. A warm free-space observation is not a reservation. A cut
  must not let takeover spend frames already promised for the suffix.
* Order the charge with the edit. Recheck the authority, predecessor and
  remaining credit at selection. Count only the first successful decision
  for an exact request. Keep the cumulative charge across elections, retries
  and equal-root edits. If adding the complete batch exceeds the lowest
  ceiling, commit the existing request-bound `NoSpace` result. Missing or
  mismatched evidence cannot establish `ENOSPC` or authorize a write.
* Reusable slots require a bound on the peak live set during ordered
  replay, including both retained views. The reclaimable format bit alone
  proves no such bound.

Renewal would require all three offers. Until selection, keep admitting
edits under the old limits. A voter must cover both possible continuations
of the same prefix. For append space, `pending_limits_fund_either` shows
that the larger obligation suffices if the cold reserve covers it. The two
limits do not add. Do not release a promise on timeout. After a crash,
recover the active generation and any outstanding promise before offering
space again. Existing journals retain their recorded limits. Any future
cutover must verify coverage of the entire committed suffix.

[FilesystemApply.v](../../../proofs/cluster-delegation/FilesystemApply.v)
checks distinct journal identities, the minimum of the initial limits and
the cumulative charge for first successes. It checks the net offer given
the [allocator bounds](../../../proofs/local-allocator/VoterAppendWindow.v),
and the reclaimable peak given the graph and batch sizes above.

For the proposed renewal, `renewal_selection_exact` checks three distinct
bindings, one generation, exact prefixes and the lowest absolute limit.
`renewal_not_additive` rejects the same offers in the next generation.
`renewal_covers_offline_voter` bounds missed edits plus further admissions
under that limit, assuming the same committed history after election.
`renewal_suffix_cost` justifies subtracting charges across a renewal. The
model assumes authenticated offers, durable reservations and exact cursor
identities. It does not prove that the allocator preserves overlapping
promises, or that a voter can recover them after a cut.

Reject an implementation if the
[skewed capacity run](../../../validation/clustered-filesystem/README.md#follower-replay-capacity)
cannot recover the last acknowledged bytes, a lost refusal charges twice,
or the reclaimable control stalls during its 70 offline edits. Also cut
takeover and renewal, retry an identical edit after election and substitute
a stale prefix. Compare sustained mounted `pwrite` + `fsync` throughput,
p95, space withheld and replay time against the current carrier. Follow the
[cluster comparison](../../../docs/design/foreground-storage-redesign.md#succession-design-and-acceptance)
for CephFS at equal failure tolerance; a local mirror is not that comparison.

### Prevent a minority campaign from interrupting rejoin

In the canonical block rejoin test, the isolated source advanced its term
without another vote. The existing leader and a third voter served the warm
read. On reconnect, the source's higher vote in an append reply made the
leader step down. The first cold read reached the gap and returned `EIO`.
Keeping the cut through the first cold read worked. A second holder roster
pass did not reliably cover the gap and is not part of the fix.

TideFS uses the Raft engine's native pre-vote. Before it increments its term, an
eligible candidate must collect matching, authenticated indications from its
election quorum. Recipients check the currently effective voting membership,
leader lease and log freshness without recording a vote. Pre-vote is not a
read barrier, a replication acknowledgement, or a real vote. A missing reply
does not count; a genuine higher vote still reaches Raft unchanged. Use the
existing TLS voter identity and bounded election connection lane, with a
separate message for pre-vote. Do not ship with the network trait's default
affirmative pre-vote response. An extra election round affects leader-loss
recovery but does not add a quorum round to ordinary I/O.

The OpenRaft 0.10 port keeps single-term leaders, the existing journal format,
and the block transition through a committed joint configuration under the
same maintenance hold. The membership append checks the exact last applied
membership ID; there is no one-step shortcut. Storage acknowledges append
after sync, and the apply responder runs after the entry is published. Stop
all old voters before starting the new package on the existing journals.
The consensus protocol rejects mixed versions. No rolling upgrade or
downgrade is supported by this cutover.

Reject the change unless the installed Linux carrier gives exact first-cold
bytes over RXE on the same descriptor in the rejoin test, after real minority
refusal. Also check that a fully isolated voter does not advance its durable
term, an actual leader loss still elects a successor, original journals reopen,
and the old-only quorum cannot finish a joint replacement. The shared voter
must also pass mounted filesystem recovery. Do not qualify physical RDMA
from an RXE result.

### Implemented fixed voting quorum

The [pool-log voter](../../../crates/tidefs-pool-log/src/voter.rs) embeds
OpenRaft 0.9.24 with single-term leaders. It runs one fixed group of voters
1, 2 and 3. Node 1 can initialize a fresh group; reopening never initializes
one. The transport must already have authenticated the pool and sending voter.
Vote and append ingress compare that voter to the message's leader/candidate.
This check is not transport authentication. An operator must never create two
fresh groups with the same pool identity, copy voter images, or restore an old
image over a live one.

The first command family is delegation control for one dataset and a fixed
logical root. Genesis membership is Raft index zero, not a grant. Later blank
entries advance the applied cursor; ordinary entries carry the complete `TDLG`
payload. A grant is the result of a committed, applied record, not a plan made
from local metrics. A timeout is an unknown outcome. Reopening rebuilds the
table from the committed prefix, not every entry present in the file. The root
is provisioned input: for arbitrary roots the log does not replicate the referenced
data. A block voter instead verifies a provisioned canonical Pool member.

The reference [store](../../../crates/tidefs-pool-log/src/disk.rs) serializes
votes and log writes. It syncs the entry bytes before publishing the
checksummed journal boundary, then syncs that boundary and its directory
before acknowledging persistence. A failed write fences the live store.
Only an uncommitted suffix may be truncated. The files require private
operator custody and a local filesystem that honors their sync and atomic
write contract.
There is no checkpoint install, voter replacement, or physical power-loss
qualification.

The canonical block operator row still seals the original leaf, even after
expiry. Operator ingress can use a reissued leaf: TLS must authenticate
it directly under the original CA, and the presented leaf must match the
key, issuer and subject of the sealed row and permit client, not server,
authentication. No roster or membership state is rewritten. Status and new
maintenance decisions still require the existing fresh quorum and exact
operands. Ordinary holder requests still use exact leaves.

An original holder service can restart with a current direct server-only
leaf from the deployment's original CA for the same key and subject. TLS
still verifies the configured server name and possession of the key on
each connection. The holder keeps the sealed original leaf as its reference;
it accepts the reissue only for that original slot, not for the promoted
route. Filesystem RPC and consensus use their existing pins. Static preflight
checks the supplied local credential; new enrollment cannot override a
leaf. The original journal, slot, incarnation, roster seal, majority
barriers and grant checks are unchanged. Reissuing only the service does
not recover a missing voter or replace a compromised key.

Roll one stopped original voter at a time; update clients before switching
its service leaf. Editing the shared deployment instead would change journal
admission and break clients using the old seal. A new roster update protocol
would add replicated state for a credential that is proving possession of the
same enrolled key, not changing membership. The normal exact-leaf path adds
no certificate parsing, and a reissue adds at most two bounded leaf parses per
new holder connection; no network round, disk write or quorum member is
added. Check on Linux with the third voter cut: the old leaf and wrong key,
subject, role or CA must not restore the holder endpoint; a holder reaching
only the renewed service must verify old ublk data, sync new data and return
its grant. A lone renewed voter must still refuse authority.

Original block consensus credentials may also be reissued on a stopped
original voter. The original roster still seals the exact leaves. The same
original CA, public key, issuer, subject and configured server name must
validate a current direct leaf allowing both TLS client and server use.
An original peer can authenticate as either side of the same consensus
slot, including as the caller to the promoted endpoint's replacement probe.
The candidate consensus identity and filesystem peers remain exact pins.
Every Raft exchange on a retained stream still checks the earlier expiry of
its two *presented* leaves. The authenticated slot and incarnation, quorum
and replacement rules, and stored journal are unchanged.

Use the sealed key rather than updating the roster or adding a replicated
certificate registry. Reissue proves the same identity, not replacement of a
lost or compromised key. Current exact leaves take the existing lookup; a
non-exact leaf costs bounded identity comparison against at most three
original peers and, on inbound calls, one server-name verification per
matching key. No per-message parse, extra message, or durable write is
needed. The acceptance check must restart two original voters after expiry,
refuse authority with only one up, then verify exact ublk reads, a synced
write and return with the third kept offline. A separate replacement run
must receive the promoted service proof through an active reissue and still
require the actual successor quorum. An expiry-stream control must still
refuse a stale authenticated session.

A stopped promoted voter may renew its holder-service leaf only after its
local journal applies the final replacement. The restarted server checks
the replacement's exact saved address, name and original leaf, then proves
possession of the same key with a current direct server-only leaf from the
original CA. The original leaf remains the serialized route and must not be
replaced on disk. A renewed listener cannot supply the initial candidate
service proof. Original and joint membership never enable a reissued slot 4
listener. This does not change the candidate consensus identity, journal
seal, original replacement receipt, or holder role.

Clients still learn the exact published route from an authenticated original
or recover their trusted saved copy by checking the same complete final
route at slot 4. Once they have that original leaf, current TLS with the
same authorized service identity can reach slot 4. No extra wire field,
server-name lookup, persistent write or per-message authorization check is
required. The route alone does not grant authority: a promoted voter alone
must refuse confirmed status and attach, and an original plus the promoted
voter must still confirm the successor quorum before serving exact data.

Slot 4 can also renew its consensus leaf separately. The original slot 4
DER is not in the Raft log; its digest, address and name are. The promoted
node keeps the original descriptor and journal seal on restart, checks the
new leaf's same key, issuer, subject, name and precise dual EKU, and requires
current direct trust for both TLS roles. It will not start renewed until it
has replayed its committed final replacement. A surviving original can
supply the old public DER only by matching its own committed final digest;
it can otherwise operate without that file, but cannot count the reissue.
Both TLS directions still check the committed candidate, and only the active
leaves set stream deadlines. The exact leaf is required for the initial
learner frontier proof and through joint membership. The new leaf is not
stored in the log or a saved route and adds no peer ID or quorum. A survivor
missing local final cannot learn it from a renewed slot 4: first have the
other surviving original and an exact/current route apply that final entry,
or restore quorum through the two originals.

An original voter's optional colocated source does not own voter restart.
An otherwise valid route whose source or sink leaf verifies historically
but has expired is disabled on reopen. Both voter listeners still require
current local voter credentials. New enrollment and static preflight refuse
the expired route. No worker starts, and this decision does not change any
reservation, roster identity, or majority threshold.

The offline `frame-source-return` profile preserves the original named
source subject and request key, but issues only client authentication and
no server name. The source uses its original authenticated checkpoint on
exactly the same block read-grant return path; neither the sink reservation
nor live source admission accepts this replacement leaf.

A canonical block writer or reader with a saved drain can use a directly signed
client-only reissue for the same key, issuer and subject to replay its
exact return. The checkpoint MAC still uses the original sealed leaf,
key and scope, and the request still names the original grant and recall.
The server authenticates the reissue against the enrolled holder's exact
scope and uses the original leaf for pending recall and committed receipt
lookups. Refresh can only advance an already-closing grant after a fresh
barrier, not start recall. The committed release continues to compare the
full pending recall at apply; a historical receipt does not change state.
A reader return removes only its exact grant; the frame source stays charged
until its own return.
The reissue can discover the published successor but cannot acquire,
write, read, retire, or poll for a new grant. No key rotation, new durable
record, edited roster or weakened fencing is needed. This trusts the
same holder key to attest drain as the ordinary return does; TLS itself
is not proof of device retirement. The only extra live lookup is bounded
by the fixed roster and targets the scope in the recovery request.

For canonical block volumes only, the pinned operator may admit one
nonvoting learner. Admission adds an exact consensus route and leaf digest to
the Raft log without changing its voting sets. The leader checks the applied
admission before sending any replication payload; OpenRaft's effective
membership can start a replication task before the entry commits. TLS must
then match the admitted leaf. The learner has its own bound journal and member
but no vote, election, or holder listener. To confirm catch-up, a voter
compares the learner's applied term, index and logical root between two fresh
quorum barriers for the same maintenance hold. The result is an observation,
not an epoch, promotion permission, or physical fence.

`cargo test --locked -p tidefs-pool-log` exercises a minority leader with a
real uncommitted suffix, election by the other majority, catch-up of the old
leader, and restart of all three voters without bootstrap. After recovery the
committed reader still prevents the waiting writer from activating. The test
links the voters through controllable in-process messages and uses separate
directories on one host. It does not qualify network security, independent
storage/power domains, or an RDMA carrier. Different local heartbeat tick
cadences reduce repeated split votes after partition without choosing an election
winner; no fixed failover time is claimed.

The [four-guest quorum check](four-guest-quorum.md) exercises a different
failure boundary: one voter per Linux guest. A stopped leader's replacement
preserves the waiting writer ticket through read-grant drain and return. A
second stopped voter leaves a reachable service without a majority. The
[live partition variant](four-guest-quorum.md#live-partition-and-catch-up)
keeps that service reachable throughout a change of majority. An isolated
voter can replay an applied receipt without becoming a source of fresh reads.
The [full voter restart](four-guest-quorum.md#cold-restart-of-all-three-voters)
recovers an exact receipt from a lone disk-backed voter before the restored
majority can resume the waiting ticket. Restart does not return the read grant.

### Implemented voter TCP transport

[`VoterNet`](../../../crates/tidefs-pool-log/src/transport.rs) carries pre-vote, vote
and append calls between admitted voters. Each side requires TLS 1.3 and
ALPN `tidefs-voter/4`. Configure one distinct leaf and incarnation per
voter, plus its socket address and expected TLS server name. A CA-valid
certificate or a matching DNS name alone is insufficient. Addresses route
the connection; the enrolled leaf identifies the voter. The read/write
holder credentials and the `tidefs-return/1` listener have no voter privileges.
The deployment must provision the same roster on all three voters and keep
private keys exclusive. This version does not implement key rotation.

Each connection carries sequential length-delimited requests and replies with
at most one call in flight. The `TDRP` 1.0 envelope uses types `0x0201/2` for
vote/request-reply, `0x0203/4` for append, and `0x0209/0x020a` for pre-vote.
The sender ID is its u64 voter
number followed by eight zero bytes. The rest of the envelope binds sender
incarnation, call correlation, request term and fixed configuration 1. Each
body starts with the 16-byte dataset and 32-byte provisioned root and is
followed by the authenticated `TEND` frame terminator. The receiver checks
both the exact body and the terminator. Each reply must name the expected
sender and match the request's family, term and fresh correlation on that
same authenticated stream. A missing terminator, EOF before a complete
frame, or data inside a frame inconsistent with its codec cannot acknowledge
replication. If an append was submitted before the connection failed,
losing the reply need not undo that append.

[The codec](../../../crates/tidefs-pool-log/src/transport/wire.rs) uses
little-endian integers and explicit tags, not an OpenRaft object dump. A log
ID is `(term,index)`; optional IDs have a one-byte presence flag. Append carries
at most 16 consecutive entries with exact IDs: fixed genesis membership,
blank barrier, or a length-prefixed `TDLG` or `TWRT` payload. A partial acknowledgement
may match the supplied predecessor or one of these exact IDs, not an arbitrary
index. Body length is checked before allocation (384 KiB cap). The listener
bounds open connections and limits both handshake and each successive
receive/process/reply interval to two seconds. Each voter keeps at most one
idle heartbeat stream and one idle replication stream per peer for reuse.
A call does not wait for a busy stream or replay a failed request in the
transport. A read barrier still requires fresh Raft replies from a majority;
a live TLS connection alone says nothing about read authority. On each
voter, at most four data and four control requests may be waiting or running
a read check. Only one check probes the quorum at a time; each request needs
its own completed check and applied log floor. The two admission budgets are
independent and the queue and probes share one two-second deadline. If Raft
reports insufficient quorum, the voter can start one new check on that same
request before the deadline. The new check must get its own majority replies
and applied floor. Forwarding and fatal errors end the check; this does not
retry a holder RPC, log submission, or RDMA transfer. Each remote
voter has two outgoing heartbeat credits and one each for log replication and
election, independent of the other voters. A read may return after its first
quorum while a probe to the other voter is still timing out; those probes must
not consume credits for a reachable voter. Restart all
unreleased voters on the same transport revision; there is no fallback to
the earlier single-call ALPN.

`cargo test --locked -p tidefs-pool-log --test socket_quorum` uses three real
loopback listeners, separate voter files and distinct certificates. It stops
the leader after granting a reader, waits for the remaining majority to elect,
and pins an outstanding read across recall. The successor cannot activate the
writer until the holder drains, returns over TLS, and the release commits over
the voter sockets. The authority delivers offers and recalls over a separate pinned TLS connection. Replaying a captured offer after retirement cannot reopen the reader, and the writer enters its gate only after receiving its own offer. A second
check with the correct follower leaf rejects an otherwise successful reply
with the wrong correlation, an extra byte or missing TLS close. These tests
share one process and host; they do not establish independent failure domains,
hardware durability or RDMA fencing.

### Canonical volume writes

A block voter must open its own canonical Pool member at the provisioned
genesis and capacity. The genesis identifies the log; it is not the current
volume root. The voter verifies the Pool's published receipt history against
the committed Raft prefix before serving after restart. Control-only voters
do not acquire a block projection by attaching an arbitrary root.

A [write entry](../../../crates/tidefs-pool-log/src/volume.rs) carries a `TWRT`
v2 header, pool and dataset, holder and incarnation, grant serial, operation
ID, fingerprint of the enrolled leaf, expected current root, aligned byte
offset and one 4 KiB block. The leader submits it to the same Raft log as
recalls. An exact retry returns the saved decision even after release. Reusing
the operation ID with different operands returns `Conflict`. On a first
attempt the voter checks the open writer and its leaf, then the expected root.
A successful canonical Pool publication records the result against the log
position. A refusal changes no data. There is no inline log-only volume or
write-record fallback.

`PendingWrite` keeps the holder pin until the caller supplies the committed
reply for the exact request. Keep the token and retry after an unknown outcome;
dropping it does not free the grant. A writer serializes local reads and writes.
`read_volume` takes a grant pin, obtains a leader barrier, checks the applied
row and reads from the verified Pool before copying under the holder gate.
The trusted local adapter and the socket write service construct the same log
entry. They never accept an asserted credential fingerprint as evidence.

### Authenticated holder write RPC

[`Client` and `Server`](../../../crates/tidefs-pool-log/src/write_rpc.rs)
use one mutually authenticated TLS 1.3 connection per call, ALPN
`tidefs-write/1`. Configure one distinct write-service leaf and incarnation per
voter, separate from the voter transport and holder credentials. A client pins
the target name and leaf. The server takes the holder leaf from the verified
session. TLS admission alone does not permit a write. The caller chooses a
voter explicitly; this service does not discover a leader or follow redirects.

The `0x0301` request and `0x0302` decision use the 84-byte envelope. Term is
zero: this RPC claims no leadership term. Configuration is fixed at 1. The
request names the holder and incarnation in the envelope, then the dataset,
target voter and service incarnation, grant, operation ID, expected root,
offset and one aligned 4 KiB block. There is no `TWRT`
field or peer-supplied log record.
The server reconstructs the log record from those operands and the TLS leaf.
A complete request must end with an authenticated half-close before lookup or
submission. The reply binds voter, service incarnation, round, dataset and a
digest of that exact log request. It returns the decision index, root, byte
count and status. A successful count must equal the requested count; a refusal
must report zero. Trailing bytes, a bare FIN or a transport timeout do not
resolve a pending operation. Both directions have a three-second call deadline;
the default shared listener has 24 incoming call slots. Each client has 12 ordinary outgoing
slots and two additional slots shared by recall polls, voluntary close, returns
and read-only write receipt lookups.

A replica can answer an **exact saved decision** from its applied prefix, even
after the writer returns. This neither appends an entry nor claims that the
replica knows the current root. If no exact decision is available, the local
table must still have the matching writer row and leaf before the server may
submit. A recalling row can submit for a committed refusal, not for authority
to change data. The committed apply check remains decisive. A missing row on
a lagging replica is not a definitive rejection. Keep the token and retry at
the leader. A different certificate cannot retrieve the original result, even
if it knows every logical operand.

The [canonical guest fault cases](four-guest-quorum.md) distinguish exact
receipt replay from authorization of fresh operations across restart and
partition. The [installed Linux runner](../../../validation/clustered-ublk-cut/README.md)
can also cut the response to a committed write on a real ublk attachment.

### Check a write receipt without submitting the write

After a writer loses a reply, `Client::write_receipt` asks one voter whether
its applied history contains the exact decision. A hit returns the original
index, root, status and byte count. A miss means **unknown**, even if every
reachable voter reports a miss. The lookup cannot propose a write, release a
grant, or establish which root is current.

The `tidefs-write-receipt/1` request (`0x030f`) has an 80-byte body: dataset,
target slot and service incarnation, grant, operation ID and request digest.
It carries no write data. The voter checks the caller's enrolled writer scope
and TLS leaf. It returns a `0x0302` decision only if the stored digest for that
operation matches. The `0x0310` miss echoes the dataset and digest. The client
checks the issuing voter, service incarnation, round and exact framing for
both replies. On a split service this protocol uses only the recall listener.

`BlockQueue::reconcile` performs this lookup for its pending write. If
`BlockQueue::retry` observes that the holder gate has closed, it uses the
lookup instead of resending the mutation. A miss keeps the write pending and
blocks flush and detach. A matching success settles just that write. The
attachment still needs clean teardown, confirmation that external consumers
are gone, and a committed grant return before another writer can proceed. A
retry already in flight when recall arrives remains subject to committed apply
ordering. The queue retains the pending operand in memory, not across a writer
crash.

The [lost-reply tests](../../../crates/tidefs-pool-log/tests/socket_quorum/process_trio/write_receipt.rs)
drop a write before delivery or discard its committed reply, then make the
data routes unavailable. Only the latter case recovers the original decision
and permits a handoff. The [four-guest partition test](four-guest-quorum.md)
checks the difference between a replica miss and a quorum decision.

### Canonical block witnesses and cache fills

On ALPN `tidefs-read/1`, `0x0313` asks for the witness to one aligned block
under an exact read grant and applied Pool root. The voter obtains a quorum
barrier, checks the authenticated holder and the live row, and reads that
block from its Pool. Reply `0x0314` binds the round, service identity and
request digest to the two fragment digests. The control response contains no
payload. A cold read obtains the matching frames over RDMA and verifies both
before publishing the block. The holder gate checks the grant again at
publication; a valid witness is not a reservation to post or publish after
recall. The cache keys retained payloads by pool and full frame reference.

### Reader pair discovery

`Client::read_pair` lets two reader processes discover each other's exact
offers and certificate leaves without sharing keys or access to voter storage.
Each supplies its own read offer, its role (source or sink), and the other
holder's identity and incarnation in the same dataset. It does not need to
know the other's grant serial. The voter matches the caller's TLS leaf to its
enrollment, takes a leader read barrier, and checks both rows in one applied
snapshot. The rows must still be open, with different holder IDs, different
leaves and the same logical root. The read does not append a decision.

`tidefs-reader-pair/2` uses the ordinary data listener and one TLS stream per
lookup. The `0x030d` request has the common 84-byte header and a 105-byte
body: dataset, target slot and incarnation, own serial and applied index,
logical root, peer holder ID and incarnation, and role (1 = source, 2 = sink).
The `0x030e` response echoes the entire request, then gives the peer's serial
and applied index, the caller leaf length (u16), the caller leaf and the peer
leaf. Both leaves are nonempty and at most 16 KiB. The pinned voter, round,
request bytes, caller leaf, declared length and authenticated end of stream
must all match before the client constructs the ordered pair.

If the snapshot contains no compatible pair, the voter sends `0x0311`: the
complete request followed by the authenticated caller's leaf, with no peer
fields. This answers only the exact request. It does not disclose which row
failed, prove a return, or imply that a later lookup will have the same
result. A follower or isolated leader that fails its read barrier sends
neither a positive nor a negative reply. The client treats a timeout, a
partial reply, or a connection without authenticated closure as no decision.
The pair lookup requires `/2` on both ends; there is no fallback to `/1`.

In `process_trio::pair`, a child source and a parent sink independently
obtained the same pair on loopback through three voter processes. After the
leader was killed, the surviving majority returned that pair. Once the source
started its return, the sink could no longer discover it, although the sink's
own grant remained open. After the source returned, the leader answered the
same request with a checked negative while it had a majority, but not after
the second voter stopped. `worker_io::pinned_pair_reply_must_match_call_and_end_cleanly`
rejects an old round, wrong voter, swapped role, wrong requester leaf,
overlong or short reply, trailing bytes, and a body without authenticated
closure for both reply kinds.

A pair describes an observation, not a reservation for future work. The peers
may query different snapshots; if either offer has changed, their setup
transcripts no longer match. Each must still pin its exact grant and map.
This RPC distributes neither peer addresses nor volume data. The pairing test
covers discovery and revocation. The [installed Linux RXE runner](../../../validation/clustered-ublk-cut/README.md)
uses this pair lookup to transfer frames between independently booted kernels.

### Holder try-acquire

`Client::try_acquire` asks for a read or write grant on the configured
dataset. It does not queue, recall other holders or cancel a waiting writer.
The service defaults to an empty enrollment list. Each voter must have the
same trusted mapping from exact certificate to holder scope and maximum access.
Changing the list does not revoke a grant. A certificate signed by the right
CA is insufficient on its own. There is no remote enrollment or leader discovery.

The `tidefs-acquire/1` request (`0x0305`) uses the data service envelope and
a 73-byte body: dataset, target slot, target incarnation, nonzero attempt
number, mode and the domain digest. The reply (`0x0306`) binds the request digest and transport
round to its result: granted (serial, applied index, root), busy or stale.
Both records must end at an authenticated TLS half-close. The client calls
the holder's offer gate only after checking the whole reply. A lost response
may leave a reservation, but cannot open the caller's gate. An old response
cannot override recall, even if it was sent before the recall committed.

If the direct filesystem writer times out without a validated decision,
report that the grant is unconfirmed and a reservation may remain. The
same timeout can follow either a lost request or a lost grant reply.
Neither `filesystem-mount` nor `filesystem-guest` may start serving or
infer that the dataset is free. Keep `Busy` and `Stale` distinct. This
changes only the diagnostic, not the retry budget or the queued handoff.

The attempt number starts at one, independent of the transport round. After
a leader barrier the service can answer an exact retry without appending.
Otherwise a new `TDLG` read/write try record (kind 7/8) goes to consensus. At
apply, only the immediate successor can be decided. A queued writer blocks
new grants; compatible readers may coexist, but a writer needs an empty
table. The latest number, intent and decision survive replay. A duplicate
`Busy` stays busy after contention clears. An exact successful retry returns
the original grant only while its row is open; it becomes `Stale` after
recall or release. A gap, an older number, or different operands at the same
number cannot grant anything. Use the same attempt after an unknown outcome
and a new one after a decided refusal. The ledger retains one record per
scope for at most 128 historical scopes per dataset, with no wrap or
eviction. Once full, it admits no new scope. Concurrent copies may occupy
two log slots but cannot create two reservations.

The socket test abandons the first acquire response without reading it,
recovers the exact grant, and retries again after leader loss. After a cold
restart of all voters, a **separate holder process** acquires a read grant,
reads the previously written cross-frame bytes, and exits without returning
the grant. Its reservation still blocks a writer. This is one host, three
voters in one process, and a separate reader process. Process exit is neither
storage failure-domain testing nor proof that external DMA has stopped.

### Uncached reads by the current writer

A remote writer can read its own committed bytes with `Client::read_writer`.
It supplies the root from its offer or its last write receipt. The client
holds an exclusive writer pin during the read; it cannot start the call if a
previous write has an unknown outcome. Unlike a read-only holder, the writer
cannot treat its initial view as immutable or serve this read offline.

The `tidefs-writer-read/1` request (`0x0307`) uses the data service envelope
and an 84-byte body: dataset, target slot and incarnation, grant serial,
expected root, offset and length. Under one applied-state lock after a leader
barrier, the server checks the open writer row, the TLS leaf and the current
root. It verifies the canonical frames it reads, returning zeros for holes.
The reply (`0x0308`) contains the request digest and exactly the requested
bytes (at most 4,032, or exactly 4,096 at an aligned offset). The holder trusts
the authenticated, non-Byzantine data
service for this uncached response; it does not install a sparse map or accept
these bytes as an independently verified frame. Only after a complete response
and authenticated half-close can it copy under the holder gate. If recall wins,
the destination is unchanged. Cancelling the call releases the local read pin;
there is no pending mutation or remote DMA to drain on this path.

### Independent voter processes on one host

The Unix `process_trio` test starts three voters, each with its own process,
TCP listeners, credentials and log directory. A fourth process runs the holder
and test supervisor. It chooses the leader by retrying one immutable acquire
request, not by inspecting voter memory. A `SIGKILL` to the process which
acknowledged a cross-frame write leaves two voters able to return the same
receipt and serve the exact bytes at its committed root. The obsolete root
fails without changing the destination.

Killing another voter leaves one former majority member. It can return its
saved receipt but cannot acknowledge a new write. The holder keeps the new
write pinned as **unknown**, not rolled back. After killing the final voter,
the supervisor starts three new processes with new endpoint incarnations,
reopens the same stores and does not bootstrap again. Retrying the identical
unknown write returns one decision; repeating it returns the same committed
index. The writer reads back the updated bytes at the new root.

This test exercises abrupt process death, not host power loss: all processes
share a kernel, physical host and storage failure domain. Bootstrap and
routing are test-supervised. No deployment daemon, physical-media durability,
multi-host timing or hardware fence follows from this result.

### Voluntary return with a committed receipt

A holder need not listen for callbacks to relinquish its grant. It uses two
separate operations on the data-service listener:

1. `Client::prepare_return` asks the leader to close the holder's exact grant.
   The `tidefs-self-close/1` request (`0x0309`) names the dataset, target slot,
   target incarnation and grant; the envelope names the holder. A leader read
   barrier and the reservation's enrolled TLS leaf qualify the lookup. The
   service commits a recall if needed. The reply (`0x030a`) binds the request
   digest to the committed term, configuration and recall index. An unchanged
   round can be reused. A later term needs a fresh committed recall. On a valid
   reply the holder closes its gate. `None` means it still has outstanding
   uses: finish or resolve them and retry. The reservation still blocks others.
2. `Client::finish_return` takes the resulting `ReturnPermit`. It sends the
   canonical 108-byte record over `tidefs-return/1` with the original holder's
   certificate. The voter checks the entire record, authenticated end of stream
   and exact enrolled leaf against the pending recall. The committed apply step
   checks the round again before removing the row. The acknowledgement (`0x0104`)
   carries the BLAKE3 digest of that record and the index of the release entry.
   The holder checks the pinned service, envelope, digest, index and clean end
   of stream. The index must follow the recall, not just echo its correlation.

Keep the permit if the acknowledgement is lost. Replaying a committed release
reconstructs the exact receipt. A voter can report that historical fact without
being leader or granting authority. The projection retains the most recent
128 releases per dataset; after eviction, a retry can fail to recover its
receipt. A missing row is **never** a successful acknowledgement. For a stale,
still-undecided round, ask the leader for the current recall instead. Neither
operation can force a dead or unreachable holder to drain.

`process_trio::voluntary_return_drains_across_takeover_and_replays_committed_receipt`
uses three independent voter processes on one host. It checks writer → reader →
writer handoff across leader death, an abandoned acknowledgement and full voter
restart. A staged cache hit cannot publish after its reader gate closes; a
receipt for the original writer cannot release its later grant. Wrong-certificate,
truncated, oversized and bare-FIN returns received no acknowledgement and left
the competing reader blocked. These are software results, not DMA fencing.

### Keep a queued writer alive when a diagnostic fails

At `tidefs/tidefs@26c345f32`, redirecting the second writer’s standard
error to `/dev/full` made it exit with status 101 after the voters
recorded its ticket. All three journals showed the first writer returning
its grant, but no withdrawal from the second. A third writer could not
mount. A process exit is not evidence that the voters can retire a ticket.

Treat the waiting ticket and unused-grant messages as progress only.
On a write error, keep polling the same attempt or finish its existing
cleanup. Do not retry the message or start another attempt. The mount
command must also keep its failure status if it cannot print the final
error. This changes neither the queue nor the mounted I/O path. It adds
no worker, network call or durable state.

At `tidefs/tidefs@256f8aaad`, a full pipe with a live reader stalled a
two-second handoff for more than 18 seconds. None of the three journals
recorded a withdrawal. The timer and signal handler share the thread
that writes the progress message. Ignoring returned errors cannot help
when the write never returns.

For a Linux pipe, stage one line of at most `PIPE_BUF` bytes in a private
nonblocking pipe. Use one nonblocking `tee` to copy it to stderr. Skip
the message if the pipe is full or the process cannot spare two temporary
descriptors. This uses one temporary data page and can consume one buffer
slot in the destination per line. Do not retry. Polling for space before
a blocking write races another writer. Changing the inherited descriptor
flags affects other processes. Dropping every piped message breaks
callers that read the ticket. Other destinations keep their usual writes;
this does not cover blocking terminals, sockets or regular files.

Check the queue record without relying on stderr. Require the second
writer to mount only after grant return, or to withdraw the same attempt
on interruption. In both cases require a third writer to mount, read the
original bytes and return its grant.

### Keep voters serving when stderr fails

The foreground voter reports listener addresses before polling its
services and reports readiness after a fresh majority. If stderr fails,
these messages must not panic or prevent consensus and the holder listener
from making progress. On Linux, reuse the [nonblocking pipe write](#keep-a-queued-writer-alive-when-a-diagnostic-fails)
for these messages. Keep the text when it can be written. A full pipe
can drop a line; it cannot change the inherited descriptor flags. For
other destinations, ignore returned write errors. A stalled terminal,
socket or regular file is outside this guarantee.

Keep the exact-member and journal checks, bootstrap, and applied quorum
checks. A successful diagnostic does not grant authority. A missing
message does not mean the voter has failed; check the journal term and
the actual holder operation. No change to election timers or network I/O.

The block voter and its frame source use the same diagnostic writer.
Check startup and return through quorum, not by waiting for a log line.
A dropped message neither admits a frame nor releases a grant. Pair
checks, provider completion, and committed return still apply.

### Queued writer and holder recall poll

Use `queue_writer` when the caller needs exclusive access even if other holders
have grants. `try_acquire` still returns a decision without recalling anyone.
Both use the same enrolled scope, write ceiling and per-incarnation attempt
sequence. On `tidefs-acquire/1`, operation byte 3 requests a queued write; 4
cancels the ticket named in the sequence field. A `Waiting(ticket)` reply
(status 4) puts the queue entry's log index in the first u64 after the status.
It is not a grant. Status 5 confirms cancellation. An older endpoint that
does not recognize an operation refuses it; all voters must understand the new
`TDLG` v1 kind 9 before admitting queued requests. No mixed-version upgrade is
qualified here.

With no reservations, the queued request grants a writer directly. With
conflicting reservations, its committed entry installs one waiting ticket and
marks **all** current rows for recall without removing any. A current recall
keeps its round; repeated queues cannot keep invalidating a holder's prepared
return. The waiting ticket blocks new grants. A caller that already holds a
row cannot upgrade in place. Retry the same queue attempt after a lost reply
or to request activation. A changed intent or a new sequence while that
caller's ticket is waiting is stale. Once there are no rows, activation commits
a new write grant with the then-current root. Only the matching principal and
ticket may cancel via RPC, and cancellation never reopens a recalled grant.
A lost cancel reply can be recovered until a later admitted attempt replaces
the principal's record.

If the writer no longer wants a grant and never received its ticket, call
`withdraw_writer` with the **original queue attempt number**. Do not retry
`queue_writer` to discover the ticket: that call can activate the writer once
the last reader returns. Withdrawal uses operation 5 on `tidefs-acquire/1`;
all voters must understand `TDLG` v1 kind 10 before accepting it. It requires
the same enrolled principal and write permission as the queue request.

- `Cancelled` (status 5): the quorum retired the attempt before it queued, or
  removed its waiting ticket. A delayed copy cannot acquire. No reader recall
  or reservation is undone.
- `Issued(serial)` (status 6): the quorum already granted this attempt. The
  response contains only the historical serial, not an offer; the client
  does not install it. If the grant is outstanding, use `prepare_return` and
  `finish_return` for that serial. A competing writer still needs its committed
  release. Withdrawal alone does not close an installed or in-flight grant.
- `Stale` or `Busy`: neither confirms withdrawal. A later admitted attempt
  replaces the previous record; the ledger is not an unlimited history. On a
  transport error, retry the same withdrawal against the trusted roster.

#### Withdraw during a leader election

At `tidefs/tidefs@d6cde45e7`, the launcher tried each voter once. After
the leader stopped with a committed activation but an undelivered offer,
that sweep ended before a new leader could confirm the issued serial.
The interrupted launcher exited in 165 ms without returning the grant.
A pending ticket also survived an interrupted wait.

On a routing error, the shared handoff launcher waits one poll interval
(100 ms) after each failed roster sweep and repeats only the original
withdrawal. The existing 12-second cleanup deadline covers all sweeps,
sleeps and the return of any unused grant. An authenticated decision or
a non-routing error ends the search. No new worker, durable record or
normal-path request is needed. A continuous outage can now delay failure
until the deadline. The caller must treat missing confirmation as unknown,
not as permission to mount or to remove another holder’s reservation.

The queue model allows a lost exchange either to miss the voter or to
commit before its reply disappears. Repeating withdrawal cannot activate
the attempt or change its issued serial. A concurrent activation can win
before withdrawal commits. The surviving majority must then confirm the
exact grant return. No election or return is guaranteed within the budget.

`poll_recall` on `tidefs-self-close/1` uses types `0x030b` / `0x030c` with the
same fixed body sizes as voluntary close. An authenticated poll of the holder's
own open row returns three zero round fields (`NoRecall`); it does not request
a recall, install an offer or extend authority. For a closing row, the leader
returns its committed round, committing a fresh one first if the applied term
or configuration changed. The holder closes its gate and reports `Draining`
or a permit. The existing authenticated return/receipt path and committed
release, not the poll, unblock the writer. Holders must poll or receive a
callback; if an unresponsive holder never returns, no timeout can bypass it.
The waiting writer must retry activation. Holders may drive the
[recall worker](#holder-recall-worker) instead of issuing individual polls.
Neither approach guarantees a handoff deadline.

The `process_trio` test queues behind two readers, cancels and requeues while
a read is pinned, and kills the serving leader. After the new majority commits
in its term it rejects the old recall round. All three stores are then reopened
with one reader still outstanding. Only its committed return allows the writer
to activate. A second writer queues behind the first: an unresolved late write
gets a committed refusal without changing the root, and the successor reads
back the earlier bytes. All three voters are separate processes on one host;
process restart is not itself a term change or proof of a physical fence.


### Holder recall worker

After installing a grant, the holder can run `Client::recall_worker(...).run()`
concurrently with its application. Only one worker can observe the installed
grant. Registration requires its exact offer, including view and mode. Its
registration does not count as an I/O pin: if the application has drained, the
worker can return the grant it is watching. An open-row poll cannot renew it.

The worker starts with a caller-provided voter slot. A failed poll rotates to
another of the three pinned service identities; a successful open-row poll
keeps the responding slot. Polls use a 100 ms delay, backing off on failure to
at most two seconds between attempts. These are pacing intervals, not a lease
or a time-to-recover guarantee. Release still requires a drained permit. The
worker keeps that permit across ambiguous sends and missing-row replies, and
replaces it only with a later recall index for the same grant and nondecreasing
term and configuration. When it verifies the matching release receipt, the
worker drops its watch token before `run()` returns. If the release commits
but the ACK is lost, the holder can install a later committed offer while
the old worker still holds its permit. The later grant can register its own
observer immediately. Resuming or dropping the old worker cannot clear that
registration: the holder clears it only for the matching serial. A local
send is not evidence that a successor may be installed. If no voter retains
the exact receipt, the old worker may never report an index.

Cancelling `run()` pauses the worker. Before its first send of each drained
round, the worker checkpoints the permit on a blocking filesystem thread. It
keeps the same checkpoint job if the future is cancelled and later resumed.
A save error leaves the writer waiting; the worker does not send an unsaved
return. The checkpoint contains no release receipt. Keep the worker to resume
normal polling or retrieve its receipt. There is no persistently supervised
daemon or restart of the holder's admission gate. An unreachable holder with
an outstanding pin can still block a writer indefinitely.

The Linux checkpoint-failure test puts a directory where the worker needs
to rename its checkpoint file. After the worker discards two temporary
files, the reader gate is closed but the writer still has its original
waiting ticket. Once the directory is removed, the same worker saves and
returns the permit. Replaying that checkpoint yields the same release index;
only after the release can the queued writer acquire. This exercises a failed
rename, not a disk-full condition or a directory-sync failure after rename.

The loopback crash test runs the reader in a separate process with its own
credential, alongside three voter processes and a writer in the test parent.
The parent queues the writer, kills the serving voter and lets a staged read
finish. The reader's worker finds another voter without a routing update; the
staged bytes never reach the application. After the worker obtains its release
receipt, the writer activates, commits and reads back its bytes. A separate
scripted TLS test fills ordinary client admission, pauses a return before its
ACK, sends a mismatched ACK, and accepts only the matching one on retry.
The lost-return test holds a real read pin through the first poll, so the
worker must poll again before it can return. The fixture distinguishes polls
from returns by the negotiated TLS protocol, not the connection count. It
checks the returned grant and holder certificate, then withholds the reply
while the quorum commits that return. The successor registers its observer
before the old worker recovers its receipt. A writer then queues on the data
listener. The successor's worker observes the recall and returns the grant;
only then does the same writer request acquire it.
These tests do not establish progress under server overload, multi-host timing,
general holder recovery or hardware fencing.


### Replay a checkpointed return after holder death

A replacement process may finish **one exact return**, not resume the old
holder. `ReturnPermit::recover` takes the original private directory, expected
scope and grant, and the same enrolled certificate and private key. Use the
recovered permit with `Client::finish_return`. An OK is the quorum's original
release index, not an acknowledgment of the checkpoint. Manual senders that
need this recovery path must call `ReturnPermit::checkpoint` before sending.

If only the trusted scope and identity survived, `ReturnPermit::recover_checkpoint`
reads that scope's single authenticated slot without a grant number. Its
`binding()` identifies the saved grant, **not necessarily the current grant**.
An acknowledgment for an older return says nothing about a newer reservation.
Prefer `recover` when the caller already knows which grant must return.

The local slot contains the canonical 108-byte return and a 32-byte HMAC.
Its key is derived from the holder's original private-key encoding with HKDF,
a distinct local context and the exact enrolled leaf. The writer syncs a
temporary file, renames it over the slot, then syncs the directory. Recovery
checks the burned-incarnation marker, file size, tag, canonical encoding,
and scope. `recover` also checks the expected grant. Neither call can change
the recall round or start a new holder.

A failed checkpoint can leave the new return readable by name. After rename,
the live holder rejects attempts to save older grants or recall rounds, even
if it could not sync the directory. Retrying the identical permit writes it
again and requires the directory sync to succeed. Reading the file is neither
proof it will survive a power cut nor a release receipt.

The `return_tls` test `visible_checkpoint_rejects_an_older_retry_before_directory_sync`
runs explicitly with `--ignored --exact` as an unprivileged user. It allows
rename but denies the directory open needed for sync. It does not inject a
media error into `fsync` or test crash persistence.

The private directory must not be copied, rolled back or shared with another
active copy of the identity. Authentication does not protect against a holder
that controls the key and lies about its own drain.

The [process crash tests](../../../crates/tidefs-pool-log/tests/socket_quorum/process_trio/return_replay.rs)
exercise three cases with three voter processes and loopback TLS:

| State at holder death | Observed outcome |
| --- | --- |
| The reader still has a pinned use. | There is no saved return. The writer still waits after leader replacement. |
| The reader saved a drained permit; the leader changed before delivery and the recall round is stale. | The replacement cannot use the saved round to release the grant. The ticket still waits. |
| The reader saved a drained permit and the round is still current. | A replacement sends the return without reading the ACK. The writer acquires and commits a write. After the sender and leader die, two fresh delivery processes both obtain the same original release index. |

A superseded uncommitted round and an evicted historical receipt cannot be
reconstructed from local evidence. These tests kill processes, not the kernel
or the holder's storage device. They do not qualify power-loss persistence,
RDMA drain, or fencing of a dead holder. The [holder VM restart test](four-guest-quorum.md#cold-restart-of-a-reader)
also cuts after the read drains but before the holder saves its permit. The
fresh kernel can replay only the previous grant's checkpoint, and its receipt
does not unblock the current writer.

A voter keeps the **128 most recent applied releases**, not the 128 most recent
RPCs. Looking up a receipt does not renew it. A lagging voter may still return
an older receipt that another voter has evicted. A failed lookup is not a
negative decision: keep the distinction between *no acknowledgement* and *no
release*. Applications that need a lasting release index must record the ACK;
the holder's checkpoint alone cannot reconstruct it.

The opt-in test below fills the receipt window over TLS. It rereads the first
receipt after 127 later releases, commits one more, then restarts all three
voter processes from their original directories. Each must acknowledge the
evicting release before the test checks the old permit. None acknowledges it;
all still report the second receipt's original index. A new reader held by
the same identity continues to block the writer until its own return commits.
The holder stays live; this checks voter-process restart, not power loss.

```sh
cargo test --locked --release -p tidefs-pool-log --test socket_quorum \
  process_trio::return_window::recovered_permit_at_release_receipt_boundary \
  -- --ignored --exact
```

### Separate server admission for recalls

`Server::serve` keeps the shared listener. To keep ordinary calls from taking
all recall workers, use `Server::serve_split` with two bound listeners on each
voter and configure clients with `with_recall_addresses`. Supply the three
recall addresses in the same slot order as the data addresses. An address
selects a route, not a principal: the expected TLS name, pinned leaf, voter
slot and incarnation do not change. There is no fallback to the data address.

| Listener | Accepted operations | Concurrent workers per voter |
| --- | --- | --- |
| Data | Read, reader pair discovery, writer read, write, try-acquire, queue, cancel by ticket and withdraw by attempt | 1–24; default 24 |
| Recall | Poll recall, voluntary close, authenticated return and read-only write receipt | 1–4; default 4 |

Each accept loop has its own limit before TLS negotiation. The listeners do
not lend slots to each other. A full listener drops a new connection without
creating another worker. Each worker uses the same three-second deadline and
the same authorization and commit checks as the shared listener. Raft voter
traffic uses its own existing endpoint.

`process_trio::split_ingress::committed_return_can_pass_one_occupied_data_slot`
uses three voter processes on one host. With one worker in each pool, a writer
retry occupies the data slot and a second ordinary call is refused. The reader
polls while pinned, drains, and obtains a committed release receipt on the
recall listener. The original data connection then receives the correlated
write grant with an applied index after release. The writer commits and reads
back its bytes. Neither a wrong listener nor a route to another voter's leaf
can substitute for the configured peer.

This reserves application worker slots, not bandwidth, CPU, file descriptors,
Raft log space or progress at the storage device. Recall traffic can exhaust
its own slots, and a holder whose work never drains can still block a writer.
No cross-host latency or overload bound has been measured.


### Aligned logical blocks

The canonical block adapter serves 4 KiB blocks. Each canonical storage frame
holds only 4,032 payload bytes after its header. Do not split a guest block
write into two independent replicated mutations: a recall or leader loss
between them could leave the block partially written.

One operation ID, expected root, receipt and retry cover the whole write.
The canonical Pool applies it at any 4 KiB-aligned offset inside the volume
capacity. A short or misaligned operand, or an old inline record, is invalid
even on replay. A witnessed peer read encodes one block as two independent
transport fragments of 4,032 and 64 bytes; neither fragment can publish a
partial block. This transport geometry does not describe the Pool's mapping.

`process_trio::aligned_block::lost_block_reply_survives_takeover_and_cold_read_handoff`
abandons the first write reply, observes the saved decision on another voter,
and kills the serving voter while the local write pin is still held. Retrying
recovers the original decision. After an adjacent block write and cold replay,
a new reader checks both blocks. A later recall prevents a staged 4 KiB hit
from copying into the destination. This exercises the cluster RPCs with three
processes on one host. It does not attach a Linux block device or certify guest
flush, reset, multi-block atomicity or a storage power-loss boundary.

### Delegated reader at the Linux block queue

The Linux adapter owns the ublk queue, device lifetime and consumer shutdown.
`serve_canonical_peer_reader` pins the installed grant for that lifetime.
It stages blocks against the committed canonical witness and uses only the
configured RDMA peer for missing payload. The adapter does not own a second
grant table.

| Layer | Responsibility on a peer-backed read |
| --- | --- |
| Pool log (`Client`, `FrameSink`, `FrameSource`) | Check the reader offer, look up the current pair at a voter, and use that pair for one transfer. The source checks the pair after authenticating the demand; the sink checks before dialing. `ReaderQueue` passes the fill callback only the missing reference. After a nonfatal attempt it asks the cache to capture the frame. |
| Delegation and cache (`Holder`, `VolumeCache`) | Pin the local grant, verify the map and immutable frame identities, assemble the block privately, and check the gate before publication. |
| RDMA stage (`DemandEndpoint`, `ReceiveDrain`) | Check the peer and fabric route, submit the operation, attribute completions, and retain an observer for an unresolved posted receive. A local completion does not prove remote publication or grant return. |
| Linux block adapter | Translate the read result to bytes or a device error. On teardown, require receive drain and consumer quiescence. It does not choose voters, interpret TLS replies, or retry a verbs post. |

Before device creation, the sink requests the complete map under its grant
using a zero-length read. A cold lookup can try each configured voter once
after transport interruption. Each network attempt has its own pin, round and
deadline; it cannot merge partial replies or fetch payload. A matching local
map needs no voter round. The returned slot is only a hint for the recall
observer and next lookup. Before selecting a frame to fetch, the pinned read
copies the slices of any pending frames now in the verified cache. If both
frames of a block were missing but a concurrent read has filled its tail,
fetching the head can no longer evict the only copy needed by this read. Only
a frame still missing at selection needs a fresh pair. A fill after selection
may still race a fetch. Cache hits and known holes need no pair, but still
need an open local read grant at publication.

A peer fill for the block reader installs the verified payload without copying
it to a throwaway output buffer. This is not zero-copy: the receiver still
copies the matched frame out of registered staging, opens and verifies it,
and stores the immutable payload. Installation checks the pinned grant even
when there is no caller buffer. A later block read checks its own grant
before publishing bytes. A receive with an explicit destination still has
to match its full payload length, including when that destination is empty.

Canonical reads capture a cache hit before receiving a missing fragment.
The private block does not depend on continued cache residency. Evicting
an already captured fragment affects later requests, not this block's bytes.
Publication still requires the live grant and the complete verified block.
`witnessed_block_is_atomic_across_mismatch_and_recall` evicts a captured
head during the tail fetch; both fragments must refill on the next read
when the retention limit is zero. The installed `--reader-cache-frames`
checks exercise eviction and refill through Linux ublk with software RDMA.

If a voter confirms that no pair exists, no source connection or receive is
started for that frame. The queue checks the verified cache for the same
map-selected frame: a concurrent fill may have installed it during lookup.
If it is still missing, the adapter returns `EIO` without copying a prefix or
stopping the device. If it is present, the queue captures it and continues
under the original read grant. Absence does not say which holder
closed: the sink’s own recall observer and publication gate still apply. An
interrupted lookup gives no pair decision, but it can fail the current block
without stopping the device if no peer connection has started. An invalid
reply or peer transfer error still requests shutdown. If a receive was
posted, the sink must drain it before the owner confirms consumer shutdown.
Neither a failed drain nor a failed confirmation permits a clean return. There is no voter payload
fallback, automatic source replacement, or CLI attachment in this profile.

After a positive pair lookup, the sink reserves its local verbs endpoint
before dialing the source. If the sink's own slot counter is full, it neither
dials nor posts a receive. The queue checks the verified cache again. A frame
still missing fails this read with `EIO`, not the whole device. A later read
must start from the grant gate and obtain a fresh pair for any remaining miss.
Only the counter's refusal has this meaning: a socket or provider reporting
`WouldBlock` is not evidence that no transfer was attempted.

Two read-only devices on **one holder and grant** have separate lifetime
pins. Confirming a clean close on either retires the shared serial, so its
sibling stops even without a remote recall. Closing one device does not
release the other's pin. Deleting both devices does not establish that their
consumers are gone, and local quiescence is not a committed return.
`cluster::shared_reader::closing_one_device_cannot_return_the_other` checks
this with two fresh Linux devices, a retained application copy and a queued
writer, all in one guest. This differs from two holders with independent
grants sharing immutable cache bytes.

The canonical quorum test stages both fragments for a real committed block
under an authenticated witness, then closes the sibling queue without an
authority recall. Publication leaves the caller's bytes and both cache entries
untouched. This test injects verified fixture bytes at the staging boundary;
it does not exercise a peer transport. The installed `--fragment-recall`
test separately checks unchanged `EIO` through direct Linux I/O when quorum
recall interrupts a cold RDMA read between its two fragments.

See the [canonical ublk check](two-guest-rxe.md#read-through-a-linux-block-device).

### Delegated writer at the Linux block queue

The optional `delegated-volume` library entry point `run_delegated_device`
uses the daemon's existing `run_ublk_live_device` loop. Its private storage
backend exposes the canonical volume as 4 KiB blocks, with one fresh
queue, depth one, no reconnect, no discard and no raw-fd bypass. Provisioning
and acquiring a fresh write grant are the caller's responsibility. The CLI
does not attach this backend.

An attachment takes the holder's single write pin **before** device setup. A
previously used writer cannot start a new attachment at operation ID one or
reset the current root by replaying the offer. An immutable-cache probe or
reader attachment needs an installed **read** grant. The holder checks that
mode before counting a use, so refusing a probe leaves a fresh writer eligible
to attach. The standalone writer-read RPC checks the local credential and
domain, range, voter slot and available call credit before taking a writer
pin. In-process volume reads and write preparation also check the pool,
dataset, canonical volume profile and byte range before taking a pin. These
checks do not authorize a read: the voter still checks the applied grant
after the majority barrier, and the holder gates publication. Once the read is
admitted to the grant, it counts as a use even if the caller cancels without
receiving bytes. Cancellation drains the read pin, not the use history.

The Linux backend submits one block to `BlockQueue`; it does not choose between
receipt lookup and write replay. The queue saves the complete operand once. Reads use the last
committed root. While a write is unresolved, a read, flush or second write
cannot succeed.

If a data call is interrupted, the queue asks the same voter for its applied
receipt, then the other configured voters. An exact receipt settles the write
without another data call. A miss says only that this replica has no matching
receipt. If the pass finds none, the queue can send **the same saved operand**
to the next data route, but only if the local writer gate is still open. It
tries at most three data routes, with at most three receipt lookups after
each interrupted call. A malformed reply or failed identity check ends the
pass. Canceling the call leaves the operand in the same live queue. Explicit
`BlockQueue::retry(id)` checks the receipt roster first, starting at `id`. A hit
requires no data connection. If no receipt is found, it rechecks the local
writer gate before attempting the saved operand at `id`. This does not recover
a queue lost with its process. The adapter stops the device if the write cannot
be settled. A receipt
does not release the attachment or authorize a new write. The single queue
has no write-back cache: it reports write-through to Linux so the kernel does
not send redundant cache flushes. Explicit managed-socket flush still checks
the preceding committed write index, not a txg root pointer or a new storage
barrier. Shutdown still requires an exact drained receipt.

A separate thread checks the holder's retirement floor between bounded voter
polls, even when the device is idle. If another client has already applied a
recall to the same holder, the device requests shutdown without a second
successful RPC. An unreachable voter is not evidence of recall. Neither a
local retirement observation nor a voter reply releases the pin. Clean teardown
requires the existing carrier's successful drain, final check for unresolved
or failed writes, STOP and DEL. The caller must **also** confirm quiescence
of external consumers (including mounts, mappings and VM caches) before the
attachment retires the serial and drops its pin. Dropping the queue, failing
that confirmation, losing the process or an uncertain device teardown leaves
the grant unavailable to a successor. After successful local teardown the
holder still needs a committed return; the function does not manufacture one.

The `process_trio::block_queue` test runs the queue over authenticated sockets
on one host. It checks lost-reply recovery, refusal to flush with an unknown
write, and that recall cannot release even a fully committed queue until the
lifetime pin drains. A failed consumer confirmation still blocks return. The
socket test does not run a kernel block device.

`canceled_routed_write_recovers_after_committing_voter_stops` withholds the
committed reply, drops the pending write future, and stops the voter that
committed it. The still-open queue asks the dead voter first, recovers the
same index from a survivor, and opens no second data connection. The waiting
writer gets the block only after the attachment drains and its return commits.
The voters in this test are separate processes in one Linux guest.

The `delegated_ublk` integration test crosses that boundary. Run it as root
**only inside a disposable Linux guest with no existing ublk exports**, with
io_uring, `/dev/ublk-control`, sysfs and devtmpfs available:

```sh
TIDEFS_TEST_ISOLATED_UBLK=1 cargo test --locked -p tidefs-block-volume-adapter-daemon \
  --features delegated-volume --test delegated_ublk -- \
  --ignored --exact flush_and_recall_through_two_fresh_devices --nocapture
```

The test checks that writing the last 4 KiB block of the canonical device and
calling `sync_all` do not increase the kernel's completed flush count. The
kernel must report write-through and no native FUA. With an aligned
`O_DIRECT` buffer, the child tries a 4 KiB transfer starting one
sector into the adjacent hole and a seven-sector transfer starting at the
last block. Reads and writes must return `EINVAL` in both cases. Direct
readback must still show the hole and the original block. This checks the
advertised interface, not persistence through hardware power loss.

The child then filled the adjacent block with nonzero bytes, verified them,
zeroed it with `fallocate(ZERO_RANGE | KEEP_SIZE)` and flushed. Direct
readback showed zeros only in the target block; the last block kept its
pattern even though the two share a canonical frame. The writer advertises
4 KiB for write zeroes and no discard. The read-only queue advertises
neither. Zeroing commits an ordinary all-zero block under the writer grant;
it does not promise deallocation or physical erasure.

The adapter distinguishes a zero in-flight count from a successful drain.
If waiting for completions fails, or a request's completion cannot be submitted,
cleanup still attempts to remove the device. Even if cleanup empties the ring
and deletion succeeds, the device owner sees an error and does not invoke
consumer confirmation or release the attachment pin.

Closing the descriptor, joining the child and deleting the device did
not admit the waiting writer. Only consumer confirmation followed by a
committed return let it acquire a fresh grant. A second child read back the
pattern and the zeroed block through the successor's new device. That child
closed its descriptor but stayed alive and supplied its cached bytes after
device deletion. Refusing confirmation kept the next writer waiting, even
after the second child exited.

Run `cluster::idle_device_observes_local_recall` in the same disposable guest
to isolate the local stop path. All three of the device's recall routes reject
connections, but a child can still write, flush and close the descriptor. A
separate control client then observes a committed recall on the same holder.
With no further consumer I/O the device disappears; the waiting writer still
needs consumer confirmation and a committed return. This does not test recall
delivery when **no** client can reach the authority.

Set `TIDEFS_UBLK_COMPLETION_ARTIFACT` to a fresh writable path for that
single-device test to distinguish native zeroing from a fallback data write:
the trace should show `write_zeroes` with `completion_cqe` and result `0`.

A direct write returning `EIO` does not establish that the write was never
committed. To check this, run `cluster::submitted_eio_does_not_roll_back_the_write`
with `TIDEFS_UBLK_COMPLETION_ARTIFACT_INJECT_ERROR_OP=write` for that test
process only (leave the injected result at its default, `-EIO`). The backend
commits one 4 KiB write; the adapter then submits the error completion. No one
retries the write. The original device reads back the bytes, and the next writer
reads the same bytes after clean close and committed return.

This differs from failing to *submit* the completion. In a separate local guest
experiment, a private build refused submission after the same backend write.
The caller still saw `EIO`, and a follower still had the exact committed receipt,
but device deletion did not discharge the attachment: the holder stayed in
`Draining` and the next writer kept its ticket. The refusal was injected before
submission, not observed as a spontaneous kernel or hardware failure.

To test a lost write reply on the same disposable guest, repeat the command
above with `cluster::lost_ack::committed`, then `cluster::lost_ack::unseen`.
The consumer submits one aligned 4 KiB direct write. A test relay either
forwards the write and withholds its genuine reply, or discards the write
before delivery. In both cases the observer sees recall before the relay
closes the stream. Only the original voter's receipt route is reachable
from the device client; the voters themselves still have quorum.

The queue checks the original voter's exact receipt first. When the receipt exists, Linux returns 4,096 bytes without
resubmitting the write. The waiting writer can read those bytes only after
device teardown, consumer confirmation and committed return. When the
receipt is missing and the other voters are unreachable, the direct write
returns `EIO`, the final flush fails, and deleting the device does not
release the grant. `EIO` is not proof that an ambiguous write never committed.

For the open-grant case, run `cluster::lost_ack::follower_receipt`. The relay
withholds a committed reply until the followers have applied that index. The
original receipt route is unavailable, and all subsequent write routes refuse
connections. A follower supplies the exact receipt. The direct write returns
4,096 bytes with **zero** subsequent write connections. Only then does the
fixture request recall. The successor verifies the root and block after
consumer confirmation and committed return.

The two consumers are real processes; the three voters share a process and
use TLS over guest loopback. This tests a raw block consumer, not a mounted
filesystem, VM cache invalidation, independent voter machines, FUA, physical
media persistence or power-loss recovery. `DeviceDrain.v` models the kernel
and consumer observations separately; it assumes the observations are true.

The [four-guest writable device check](four-guest-quorum.md#stop-a-voter-between-linux-block-writes)
uses separate voter kernels and cuts the granting voter between adjacent direct
writes on one open descriptor. One variant writes first on a survivor; the
other reads at the previous receipt root before the next write, after the
survivors have elected a leader. Both use the same queue and holder services.
