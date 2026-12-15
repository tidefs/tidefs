# Delegation safety model

Run `proofs/cluster-delegation/check.sh` with Rocq (checked with 9.3) and
`ocamlc` plus Python 3. No board or cluster is needed. The script rechecks the `.vo` files,
audits the listed theorems for assumptions and runs an OCaml handoff using the
extracted transition functions. It builds outside the checkout.

`Holder.v` models one originating cache domain, incarnation and dataset. A
monotonic floor closes older grants even when recall beats offer. Each admitted
operation pins a `(grant, use)` until its last side effect. `no_resurrection`
covers unbounded subsequent event lists, not just the two deliveries in the
example. `cannot_return_undrained` covers arbitrary interleavings lacking the
matching completion, including duplicates of other completions. A write needs
a write grant. Delayed or missing completions can prevent progress indefinitely.

`PoolApply.v` also checks `seed_report_exact`: given a selected offline volume,
inspection reports its exact identity, digest and capacity only for a complete,
unbound Pool with a verified reachable closure. The model assumes import
custody and closure verification supplied by the existing implementations.
It does not prove hash properties, disk copying, voter bootstrap or grants.

`FilesystemSeed.v` models the canonical filesystem seed report as a
transcript of Pool and dataset IDs, sorted name bindings, and ordered inode
IDs with their exact bytes. A different physical root or placement leaves
that transcript unchanged. Reporting requires custody and a complete,
verified canonical view. The model assumes an unambiguous length-framed
encoding and collision resistance of its digest; it proves neither claim.
`validation/clustered-filesystem/seed.py` checks the real CLI and Linux FUSE
path, including corruption and writer-custody refusals.

`FilesystemCursor.v` relates a bounded selected member cursor to the
successful prefix independently reconstructed from the committed journal.
It checks that a mismatched prefix is refused and an already selected rename
is skipped. The history digest abstracts an unambiguous collision-free
encoding; physical cursor publication and readback are outside the model.

`FilesystemStart.v` adds voter admission to that pairing rule. A serving
voter needs the exact verified member and journal, plus complete replay of
its committed prefix. An explicit bootstrap needs pristine slot 1. These
properties assume the storage and consensus implementations supply the
model's observations; see the installed voter test for that boundary.

`FilesystemBinding.v` models voter enrollment in the selected member root.
Ordinary writable admission refuses a bound member. A voter can reopen only
with the exact selected enrollment and verified local journal. A cut before
binding may leave an orphan journal, but the journal is not authority on an
unbound member. The model assumes recovered inputs and exclusive custody;
binding a voter in the real carrier still needs an end-to-end cold reopen.

`FilesystemApply.v` composes the existing one-directory rename rule with
committed writer admission and exact reply recovery. A new success requires
an open grant and the exact logical predecessor. A repeated operation digest
returns the saved decision without changing the root. A reply is allowed only
when the same apply stamp occurs in both the committed projection and the
member's verified applied prefix. A live mount pin retains the reservation
across recall and excludes a successor. This is the model for the first
quorum-backed canonical FUSE mutation, not implementation evidence. The
adapter must prove teardown before ending the pin. The model assumes an
exact authenticated command and a verified selected member; it does not
establish deterministic allocation, FUSE cache drain, TLS or Raft behavior.

`Reservations.v` models a single dataset's committed reservation table. The
issue sequence is dataset-wide (stronger than per-holder freshness). Acquire
refuses incompatible holders. A recalling row remains incompatible until
removed; removal requires the exact holder and serial and a recalling row.
`no_competing_writer` says a writer is the sole row after any command history.
`returned` takes an **already authenticated and qualified** return; the proof
does not show that a peer produced it from the holder gate. There is no timeout
release, recovery shortcut or external fence oracle in this implementation.

The executable history admits two readers, reorders recall before offer,
leaves two operations outstanding across recall, replays a completion,
hands off to a writer, and returns to a new read grant on the original holder.
The extracted program uses small nonnegative integers for this witness. The
Rocq proofs use naturals, not wrapping machine words. Neither one proves a
production codec, persistent restart, root-pin lifetime, quorum, a fair waiting
queue, RDMA quiescence, or that a stock kernel mediates every cache hit. See
the [protocol and carrier boundaries](../../openspec/changes/design-verified-tidefs/delegation.md).

`ReturnWire.v` proves that acceptance of a well-shaped record for a pinned leaf
implies equality of the leaf and of **each** serialized field. `EmitReturn.v`
renders that layout into the Rust receiver's `return_record.inc`; the checker
rejects drift. The field-to-Rust projection, LE primitives, certificate
enrollment, TLS implementation and caller's expectation are trusted here.
`cargo test --locked -p tidefs-delegation-rpc --test return_tls` exercises
independently encoded records at the actual TLS receiver over loopback TCP.
Neither the theorem nor a TLS close establishes that the holder drained its IO.

`CountedHolder.v` relates the holder's bounded count to `Holder.v`'s list of
use identities. In reachable states the identities are distinct. Begin adds
one; finishing a live, exact token subtracts one; forgetting it does not.
`frozen_probe_preserves_unused_writer` distinguishes a rejected cache probe
from an ordinary read on a writer: only the latter advances the use history.
`frozen_pin_requires_reader` connects a successful probe to the same pin count. The
counted recall decision equals `can_return` even when an older recall arrives
during a newer grant. The correspondence relies on Rust's private, affine `Use`
and serialized gate updates, not on caller-supplied completion IDs. The proof
does not show that an adapter called `complete` at the right I/O boundary.
The TLS integration test holds a worker in an actual socket read across recall,
then sends and retries the permit only after completion. It also checks refusal
to start a second holder with the same scope in the original state directory.

`CachePublish.v` proves that after recall, no sequence of later holder events
can authorize publication of a staged read for that or an older grant. A
permitted publication must match the view and a resident read grant. The
proof models the locked decision, not the hash function or compilation of the
Rust lock and copy. `cargo test --locked -p tidefs-delegation-rpc --test
volume_cache` exercises the implementation on three real member files: it
checks placement-independent logical identity, a verified warm hit, refusal
after recall, and that discarded fills cannot mask a later media error.

`recalled_source_preserves_setup_and_pending_sink` connects the submission
gate to the one-session peer model: even a ready session cannot submit after
source recall. Finishing that unposted source use is not a completion on the
sink's queue. Without a matching local report, the posted sink remains pinned.

`WriterWait.v` checks an arbitrary waiting interval. If a reader reservation
was present and no committed matching return occurs, unrelated releases,
recalls, arrivals and writer activation attempts cannot make that reader go
away or activate the writer. Authenticated but uncommitted evidence has no
transition. This proof assumes the committed stream rather than constructing
it. `cargo test --locked -p tidefs-delegation-rpc --test authority_handoff`
checks the Rust path with two real loopback TLS returns, a blocked writer,
record replay into a new table and a changed recall round.

`CommittedPrefix.v` checks the local log rule: append, truncation outside the
committed prefix, monotonic commit advancement and restart preserve every
previously committed slot and its replayed reservation decisions. It assumes
Raft selects the commit boundary and a successful atomic image replacement
survives recovery. It does not verify OpenRaft, host `fsync`, the disk codec
or a physical cluster. See the pool-log tests for the executable boundary.

`VoterReply.v` checks reply attribution for a fixed roster: one accepted reply
cannot identify two distinct call contexts, two distinct roster slots cannot
use the same TLS leaf if pins are unique, and a partial acknowledgement cannot
advance beyond the predecessor and entries in its request. The model assumes
TLS supplies the authentic leaf and the decoder supplies the envelope fields.
The socket and codec tests check those boundaries; the proof does not verify
TLS, the Rust parser, or OpenRaft.

`FilesystemEditStream.v` checks that an authenticated connection still needs
an increasing, complete request and fresh edit authority for each round.
Only a complete, exact Written or NoSpace decision may park the stream
within its remaining budget. An interrupted receive is unknown, not a new
operation. The model assumes the frame decoder, TLS peer pinning and exact
digest binding, and does not model socket deadlines, Raft or disk durability.

`InFlightOffer.v` follows an offer selected from one applied reservation across
arbitrary authority and holder steps. The original owner and grant remain in
the table, or that holder can already return that grant permanently. Once the
row is gone, redelivering the captured offer cannot admit a use. The release
step assumes authenticated drain evidence for the matching owner/serial; the
return protocol implements that premise rather than proving it cryptographically.

`StageDrain.v` distinguishes idle setup from a posted work request.
`recalled_idle_setup_failure` shows that recall waits for the setup pin; if
allocation fails before a post, dropping that pin permits local return only
if there are no other uses. Once a WR is posted on a dedicated QP and CQ, a normal
receive needs a matching success. In discard mode, a flush report can retire
the local pin only after an explicit flush request for a receive and an exact
QP and work-ID match. An empty CQ or the request alone cannot discharge it.
`resumed_flush_ends_exactly_one_use` shows that empty polls before and after
a matching flush produce exactly one end-use event for the posted receive.
`recalled_send_resumes_once` shows that empty waits on either side of recall
do not retire a send: its matching completion ends the use once, even with a
duplicate report. Once quarantined, even a later match cannot release it. The model
assumes the provider attributes completions correctly; it does not verify DMA,
the C shim, or hardware teardown.

`CommittedWrite.v` uses the reservation table's actual recall transition. A
closed grant cannot change the root, and a fresh root change requires an open
writer and the expected old root. An exactly retried, already decided operation
returns its first outcome even under a different reservation table. The model
abstracts immutable contents and request digests; it does not prove a BLAKE3
property, byte-level codec correctness, Raft, or hardware persistence.

`WriteHistory.v` checks when a replica may return an old write receipt without
a leader round trip. Lookup must match the authenticated leaf, scoped operation
key and exact request digest. Once found, a receipt remains the same under any
extension of the committed prefix. `scanned_receipt_has_witness` traces any
receipt found across routes to one responding replica. If every responding
history is a prefix of the same committed log, `follower_scan_agrees_with_committed_prefix`
shows that looking up the operand in that log gives the same decision. An
absent receipt is not a negative decision.
This assumes authentic credentials and exact digest identities; it does not
establish TLS or collision resistance.

`PeerFrame.v` models one source/sink setup. In every event sequence from an
unused endpoint, a send requires a posted receive and authenticated readiness,
and at most one send occurs. A ready message for a different session does not
advance the state. TLS exporter separation, AEAD authentication and correct
provider behavior are assumptions; this is not a cryptographic or NIC proof.

`TryAcquire.v` composes the remote attempt counter with the reservation table.
An old number cannot create a reservation, and a successful retry needs the
same serial in an open row. The non-queuing acquisition preserves writer
exclusion. The model assumes a correctly authenticated scope and an ordered
committed log; it does not prove enrollment, TLS or leader election.
The operator-facing acquisition also treats exhausted routes as unconfirmed:
transport loss does not mask an authenticated decision or a terminal error,
and only a validated reply supplies a decision. A lost reply says nothing
about whether the voter committed the attempt.

`WriterRead.v` separates the authority's read from its later publication at the
holder. `refused_calls_preserve_writer` checks that any number of pre-admission
refusals leave the holder untouched. `cancelled_admitted_read_spends_writer`
checks the other side: cancellation leaves no outstanding read pin but does
not restore the fresh grant’s use counter. Both properties cover a read-mode
pin taken by the local voter and a write-mode pin taken by the writer RPC on
a writer grant. The model takes local admission as input; it does not check
the Rust scope, profile, byte-range or RPC-budget predicates.
A staged response requires an open writer and an exact applied root;
a closing writer cannot stage bytes. `survivor_read_before_next_write` checks
that an open writer on a different voter can stage the same bytes at the
receipt root, and cannot stage bytes from a different applied root. It
assumes the same root denotes the same contents at both voters. Once the
holder recalls the serial, later
events cannot make even a previously staged response publishable. The model
assumes the leader barrier, the authenticated reply and the frame reader; it
does not prove consensus, TLS or device durability.

`ReleaseReceipt.v` models the bounded FIFO of recent release decisions. An
acknowledgement from it must name an exact committed return and its slot.
Starting a recall cannot produce a receipt, and eviction cannot manufacture
one. The model assumes correct committed apply events and treats the enrolled
leaf and full recall as one exact identity; it does not prove TLS or quorum.
`replica_receipt_has_committed_slot` applies the same check to a follower:
if its applied history is a prefix of committed history, a retained receipt
names an actual release in that history. `retained_receipts_agree` assumes one
release slot per exact return and proves that two hits agree; neither replica
is required to retain the receipt forever.

`QueueRecall.v` models a committed queue entry with conflicting reservations.
It marks every row closed but retains its owner and grant. Cancellation of a
pending ticket requires the modelled owner and ticket and leaves every recall
intact. Combined with `WriterWait.v`, any one row lacking a matching committed
return still prevents activation. This proves an exclusion property, not that
a holder will poll, respond or drain within any deadline.

For one admissible queue sequence, `withdrawn_queue_never_issues_again`
checks both withdrawal before submission and withdrawal while waiting. Later
submissions cannot turn a confirmed cancellation into a grant. If issuance
wins the race, `withdrawal_after_issue_identifies_same_grant` preserves the
serial. These statements assume ordered commits for an authenticated attempt.
The socket tests additionally delay an actual grant reply through a committed
return, and reopen three voter stores after discarding both a waiting reply
and a withdrawal acknowledgement.

`handoff_attachment_needs_live_offer` models the CLI accepting only a live
queue grant before stopping. `handoff_withdrawal_cannot_attach` distinguishes
a historical serial returned by withdrawal from authority to attach a device.
These checks assume the RPC authenticates replies and the launcher stops
retrying the original queue on withdrawal. The cross-kernel ublk gate tests
recall of both live RXE endpoints and withdrawal with a pinned source.

`RecallWorker.v` models an observer for one grant. Pauses and inconclusive
polls preserve its state. A newer drained permit cannot regress the recall
index, term or configuration. A report names an exact committed return from
`ReleaseReceipt.v`, and later inputs cannot change it. For a retained worker,
`release_watch_needs_exact_ack` proves that only a matching acknowledgement
consumes its token during `run`; `completed_worker_keeps_no_watch` proves that
later inputs cannot restore it. The holder separately records which grant is
being watched. `unacknowledged_watch_cannot_exclude_successor` shows that an
old token cannot block registering a newer installed grant, and that duplicates
for the current grant are refused. `old_watch_drops_preserve_successor` shows
that dropping any number of earlier tokens leaves the current registration
intact. Dropping a worker does not release its reservation. The model assumes the
holder's drain check and the pinned voter's authenticated receipt. It does not
establish that a voter will reply or a worker will get CPU time.
`visible_floor_after_sync_failure` models saves serialized by one live holder.
Once it renames a newer permit, an older grant cannot replace it, even when
the directory sync failed. An identical retry still needs a successful sync.
The model does not choose which file survives a power cut.
`first_submission_exact` models the first send of one newly selected permit:
failed checkpoint calls do not authorize a send. A successful save still does
not establish release; `report_requires_saved_permit_and_release` also
requires an exact committed receipt. The checkpoint result is the outcome
of the whole save, not just a successful rename.
`recovered_return_requires_drain` traces a recovered checkpoint to an earlier
drained permit; `burned_gate_only_replays` rules out acquiring or changing a
permit after death. `unsaved_drain_dies_with_reader` covers the gap before
checkpoint installation: the drain changes only RAM, so death and recovery
leave the previous slot unchanged, even if it is empty.
`old_checkpoint_keeps_writer_waiting` connects recovered
serials to the waiting-writer model: a historical receipt names an earlier
release, and even a committed return of that old serial retains the newer row.
These claims assume the private slot exposes a complete
authenticated installed value, not that any particular storage device survives
a power cut.

`SplitIngress.v` checks the two worker counts used for split server admission.
Accepting or reaping ordinary workers leaves the recall count unchanged over
any sequence of such events. Both counts remain within their own limits; a
full recall pool cannot borrow an ordinary slot. The model starts at the two
accept loops. It does not model TLS, the kernel socket queues, CPU scheduling
or eventual completion of an admitted call.

`AlignedBlock.v` checks the eight logical 4 KiB blocks against the 4,032-byte
canonical payload geometry. `device_block_exact` relates the fixed queue's
512-byte sector coordinates to one in-bounds 4 KiB block; it does not
extend the device interface to the shorter ranges allowed by the RPC.
Each block needs exactly two adjacent frames;
every nonempty admitted byte range needs at most two. The abstract block
update changes exactly the requested bytes and preserves its neighbours.
`adjacent_commits_preserve_both` composes two such updates: if the second
starts from the first committed image, both new blocks and every byte outside
them have the expected values. `zero_after_neighbour` checks the reverse
order: zeroing the left block preserves every byte of the right block.
These results assume ordered application. They do not prove election, flush
durability, or that the Rust encoder or the disk implements the update. The cross-frame replay and readback test exercises that boundary.

`DeviceDrain.v` models the exclusive block attachment from admission through
clean teardown. An ambiguous write retains its operand and blocks flush. A
matching successful write receipt is not a teardown; no ordinary queue event
discharges the attachment's `Holder` pin. For two readers on one serial,
`sibling_close_stops_but_cannot_return` shows that closing one makes the
other observe retirement, but return stays blocked until the other pin is
released. `sibling_close_refuses_staged_block` connects that same local close
to the block publication check: even a fully captured block cannot be published
under the closed serial, regardless of later holder events.
This assumes distinct use tokens for the two attachments and confirmed consumer shutdown;
it does not prove that the owner can stop every consumer.
`replica_miss_preserves_queue` and
`replica_hit_requires_applied_decision` connect this successful drain path to
`WriteHistory.v`: a miss leaves the pending operand unchanged, and a successful
hit identifies a written decision in that replica's applied history.
`resumed_replica_hit_settles_without_detach` covers a lost reply and any number
of inconclusive probes followed by an exact hit. With no new submission it
settles the write, keeps the attachment, and preserves the open or closed gate. `recalled_origin_miss_blocks_clean_close`
keeps the operand pending even if a clean-close event is attempted. These
claims assume authenticated identity and digest binding; they do not prove
replica catch-up. The clean-close event assumes both
kernel drain and external-consumer quiescence. It does not prove either from
a file descriptor, a callback, or a Raft receipt.

`locally_recalled_device_stops_before_return` checks that once the holder has
applied recall, a device observing its retirement floor requests shutdown even
without another recall reply. The attachment pin still blocks return.
`route_failure_alone_does_not_stop` distinguishes an unavailable route from a
retired grant. These statements describe the decision, not a bound on how
soon the observer runs or the kernel finishes draining.

The `DeviceDrain` close observer distinguishes the kernel's clean report from
the external consumer's confirmation. Only the latter, after the former,
can detach a drained queue. A failed kernel drain or a refused confirmation
leaves the observer stranded, even after later cleanup observations. The `delegated_ublk` guest test
exercises both paths using process exit or a retained application copy; it
does not model every Linux buffer or provide an external fencing mechanism.

`NativeBlockCompletion.v` specifies the planned native blk-mq boundary.
A result can publish only while the kernel gate is open and the attachment,
sequence, operation and length match the one pending request. A result
from a retired attachment cannot complete the successor's request, even
if the sequence number is reused. Recall stops both submission and
publication; exact reconciliation can settle pending work but cannot
reopen the gate. Eligibility to request return still requires an observed
join, zero openers and no other consumers. Installing a fresh attachment
assumes the exact quorum return; a local stop does not supply it.

This model treats slot publication (including the copy into the request)
and closing admission as atomic at one gate. It assumes verified replies,
non-wrapping identities and accurate Linux drain observations. It does not
establish Linux cache exclusion, scheduler progress, host fencing, or an
implemented native clustered disk.

`NativeFilesystemPublication.v` models the separate kernel completion gate
for the proposed clustered VFS attachment. Path, attributes, directory and
read results require a verified current view; rename success requires an
exact commit for the saved edit recipe. Stop excludes dispatch and all
successful completions. A late reply can settle the exact edit without
reopening the gate; return also requires a joined kernel and no references.
A fresh mount refuses a predecessor's reply even when Linux reuses its
local request number. This assumes trusted observations, stable edit
operands and an authenticated return or qualified fence. It does not
establish Linux hook coverage, kernel drain, or a mounted carrier.

`PairLookup.v` models the read-only voter lookup in one applied snapshot. A
successful source query binds its credential, serial, applied index and root;
the corresponding query by the sink in that snapshot yields the identical
ordered pair. A closed peer cannot be selected. A delayed result cannot make
the holder accept work after that serial has been returned. The model assumes
an authenticated principal and a post-barrier snapshot. Successful rediscovery
takes both rows from one validated round; switching voters cannot reopen a
retired local gate. `checked_decision_witness` covers negative replies too:
the pair must be absent in an answering snapshot. Without a validated round,
`no_validated_round_no_decision` gives an unknown outcome, not absence. `no_open_source_no_miss_route` rules out a route for a new
miss if every validated snapshot omits the source or marks it closed. This
does not invalidate a local hit under a still-open sink grant. In the opposite
direction, `admitted_demand_has_current_pinned_rows` requires two open rows in
one post-request snapshot, with leaves matching the TLS connection. This is
source admission, not a proof of TLS or a guarantee against a later recall.
The model proves neither
that two network calls see the same snapshot nor that a verbs queue drained.

`PeerCache.v` proves the FIFO payload retention bound, including zero
retention. `BlockCacheRead.v` ties a checked block witness and its exact
captured fragments to publication under the holder gate, and models why a
foreign pool cannot supply an otherwise identical frame reference.

`CanonicalBlockWitness.v` specifies the bounded two-fragment witness. A non-Byzantine voter reads one canonical 4 KiB block,
then returns two ordered frame references, correlated to the exact holder,
grant, applied index, root, and block. The peer does not choose the references.
Publication requires both verified fragments and a still-open local read gate.
The model assumes correct authentication and translation of the selected Pool
block into frame references. It is not a cryptographic proof against a
misbehaving voter, a check of the wire codec, or a hardware test.

`CrashReplay.v` proves that replay of a well-formed stable log preserves an
earlier holder reservation if none of the newly committed commands returns
that exact holder and serial. A fresh write acquisition then fails, even
outside a writer queue. This assumes the storage model preserves the committed
prefix and that `Returned` represents qualified evidence; process exit and
queue cancellation are not such evidence. It does not prove a dead holder
can be recovered or fenced.

`pending_then_late_completion` combines the staged work-request trace with
cache publication: after local recall, a pending poll cannot permit return and
a later matching completion cannot publish under the retired grant. It does
not imply that other pins drained or the authority committed a return.

`QuorumCut.v` models the three fixed voter slots during a two-way partition.
Two distinct responses from the current round cannot both come from an
isolated slot. After the cut moves, a fresh majority needs the restored slot.
Lookup of an already decided request in the applied history does not require
a fresh round. This model does not prove Raft, persistence, or liveness.

`FrameDemand.v` checks source selection against a local map and cache. The
pair, requested ordinal and frame identity must agree, the ordinal must be in
range, and recall prevents a new selection. An empty load cannot enable a
post; recall between private encoding and the final provider call prevents
submission. An ambiguous post is distinct from a gate refusal before the
provider ran. The model assumes authenticated
context equality; it does not prove TLS or digest collision resistance.

`device_close_and_receive_flush_are_separate` covers a read-only device and
its posted receive on the same recalled grant. A matching flush retires the
receive use, not the device attachment. Releasing the attachment alone cannot
drain the receive either. The model assumes distinct pin identities and a
trusted provider; the two-guest `unsent_frame_sink` test exercises this split
through the Linux block device.

`BlockCacheRead.v` models publication of a complete logical block from a
checked sparse map. Each selected frame must have been observed in a verified
cache snapshot during the pinned read; the final read gate must still be open.
`assembled_block_has_witness` traces each private slice back to a snapshot.
`shared_frames_separate_reader_gates` uses the same captured frames for two
readers. After one observes recall, it cannot publish; the other can publish
exactly while its own gate admits that view.
`checked_miss_separates_block_results` connects this to the pair-lookup model:
a checked absence has a voter snapshot as its witness. In contrast,
`interrupted_lookup_separates_block_results` gives no decision after any
number of interrupted lookups. Under the same open gate, a fully resident
block remains publishable, but a block missing an allocated frame does not.
A later read depends on its own verified frames and open grant. Neither
theorem promises that the device or grant remains live.
`last_missing_capture_decides_block` covers a fill during lookup. If the read
has already captured every other required frame, it can publish exactly when
the final snapshot includes the missing frame and the publication gate is open.
`rechecked_demand_witness` shows that a demand names a pending frame absent
from the cache snapshot taken at selection. Under an open grant,
`open_read_needs_no_demand` shows that no demand is needed exactly when all
remaining frames are resident. Neither result predicts a later cache snapshot.
`single_slot_snapshots_suffice` checks that the two frames can come from
different snapshots. `eviction_between_fill_and_capture` distinguishes the
reader that missed the head from its sibling that already captured it. A
fresh read can capture the two frames in the opposite order.
`recall_between_demands_stops_read` checks the sink's
next selection and final publication after the read grant closes. It does
not model cancellation of a fetch already selected or prove that a device has
drained. An absent map is distinct from a block with no allocated frames. Neither an unfilled allocation nor a delayed fill
after recall can yield a successful block. The model covers frame identities
and publication, not byte offsets, the Linux block queue or device fencing.
