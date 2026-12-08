# Read and write delegation with explicit return

## Where it fits

A pool is the transaction and consensus domain. A delegation is permission to
use the **live** view of one filesystem or volume at the originating cache domain;
it is not a storage placement, a POSIX advisory lock, or permission to respond on
behalf of a quorum. Local-only pools do not join this protocol. The starting
scope is a whole dataset: rename, append, EOF, negative dentries, volume geometry
and management paths cannot escape a byte-range or inode conflict check. Granting
access to another principal still requires its own access check. Two kernels on
the same host are two cache domains. A named, immutable snapshot has its own
identity, pins and access checks; it is not a cache of the live dataset.

This extends the [cluster protocol](cluster-protocol.md), not the legacy lease
pilot. In the old tree `cluster_vfs_rpc_client.rs` renews authority and retires
its adapter on expiry; `cluster_vfs_rpc_owner.rs` dispatches under a lease-derived
writer fence. Neither establishes that another kernel has drained a mapping.
In the revision-2 path, `AttachedNamespace` and `AttachedVolume` start from a
local member, and the canonical frame verifier takes its expected identity from
an independent manifest. Do not export that member's physical offsets as peer
object identities, or silently introduce peers into local reads. The research
note identified by `requirements.md` (§§4.7, 5, 8, 9.7, 12) distinguishes cached
bytes from permission to serve them. [`mounted-profiles.md`](mounted-profiles.md)
and [`guest-interfaces.md`](guest-interfaces.md) identify cache hits and DMA
that a daemon cannot intercept. The delegated profile requires a port that
actually controls these paths; the exclusive-attachment baseline remains valid.

## Authority and RPC contract

* The replicated state machine keeps the set of reservations: zero or more
  read-only holders, **or** one writer who may also read. A reservation counts
  from committed issue, even before the offer is delivered, until committed
  return or proven external fence. A recall in progress still counts. Serialize
  admission and conflict checks with pool commands and replay the same table
  (including recalls, sequence high-water marks and dedup results) on takeover.
  To avoid starvation, a pending incompatible request closes admission to new
  conflicting grants until handoff/cancellation. Never wait for recalls while
  holding a lock needed to complete previously admitted work.
* `Acquire` is a deduplicated operation. `Offer`, `Recall` and `Returned` name
  the exact pool, dataset, holder, holder incarnation and nonzero grant sequence.
  Use a non-recycling monotonically increasing sequence in that scope; on
  exhaustion refuse new issues. Only one reservation per holder/scope at once.
  Issue and recall are committed **before** sending. Retries reuse their identity;
  connection correlation, leader term and grant sequence are different fields.
  Bind the mode and committed logical view (index and root) to the offer. An
  authenticated session binds peer identity and message direction. A successor
  leader may resend an existing decision; leadership alone creates no new right.
* A read holder may answer multiple operations against the pinned read view
  without an authority round trip. If a read would mutate visible state (for
  example an atime update required by its mount profile), it is not a pure cache
  hit: route the update through compatible authority or refuse that profile. A writer may cache clean state and prepare
  mutations without re-acquiring the delegation each time. It serializes its
  local observations with its own committed mutations; **no** accepted write,
  append, flush, FUA or management mutation succeeds from dirty client RAM. The
  deterministic apply path checks the grant and operation ID and commits data,
  metadata and result together. Track pending outcomes by durable operation ID.
  Reject new mutations under a recalling grant at apply; reconcile previously
  committed results first. Unknown is not failure-with-no-effect. A writer may
  not keep serving an old view past an unresolved write. Non-delegated readers,
  repair, rollback, ACL changes and management writers must respect conflicting
  grants too; a quorum read of an old root is not permission to bypass a writer.
* Recall closes the holder's admission gate **before** draining already-admitted
  calls, pathwalks, dirty staging, VM/guest queues, DMA and mappings. Release all
  live-view pins/access paths or invalidate and prevent their reuse. Only then
  send `Returned`. Remember retirement even if the offer has not arrived; a
  duplicate old offer can never reopen the gate. If a client restarts without
  its retirement state, never resume its old incarnation. Reconnect alone is
  not a new identity. Persist the retirement floor before returning if allowing
  same-incarnation recovery. Restart without either guarantee is a refusal.
* The authority consumes `Returned` only for the matching recalling reservation
  in the committed table. Duplicates are harmless. Upgrades/downgrades release
  the old right and acquire a fresh one; two readers cannot upgrade in place.
  Loss, timeout, election or channel close is not quiescence. An external fence
  must prevent old cache observations, reattachment **and** old storage/DMA
  effects, including work already submitted. Without evidence, report which
  holder blocks the transfer and remain unavailable. A missing reply to a
  committed return is safe to retry. New grants bind the post-drain view.

### Inspect a blocked writer ticket

`Client::writer_wait` answers “which reservations still block my ticket?” on
an authenticated acquire stream. A voter first crosses its leader read barrier.
The reservation table then checks the exact ticket and enrolled principal and
reports the holder ID, incarnation, grant serial, mode and recall flag for every
outstanding row, together with the applied index. The recall flag means the
authority requested recall, not that the holder received it or drained. The
report contains no root, certificate, or usable grant. It does not probe the
holders or claim they are alive or dead.

A write-enrolled caller gets no report for an unknown, foreign or finished
ticket. A read-only principal cannot issue the query. A failed RPC, including
a call to an older server that does not recognize it, leaves the result unknown.
An empty report is different: the ticket was current and had no blockers at
that index. Only the ordinary queue operation can activate it. Inspection
never proposes a command, cancels a ticket or changes admission.

In the [five-guest source-loss test](five-guest-rxe.md), the report changes
from two recalled readers to the source alone after the sink's committed
return. The fixture knows the source VM was stopped; the quorum only knows
that its reservation remains. The node-drain fence token is not a revision-2
return, and neither a timeout nor removal from enrollment releases a row.
There is no administrative force-release RPC in this profile.

## Data transport and cache lifetime

Use one bounded semantic RPC protocol over an authenticated stream or RC
SEND/RECV. Keep recall, return, election and completion credits independent of
bulk frame traffic. Reserve receive space before issuing credits; cap each peer
and the pool. Check envelope length, message type, principal, pool, incarnation
and request binding before treating any payload as authoritative. Do not
negotiate silent weaker authentication or durability on transport fallback.
Cache immutable bytes by trusted frame identity under the correct pool; verify
all canonical bytes against the pinned manifest, not against a hash supplied
by the responder. A clean frame can survive recall as data, **never** as a right
to serve a mutable name, mapping or block. Fence fills and delayed replies by
the issuing grant and root at installation and at use.

The legacy `crates/tidefs-transport/src/rdma.rs` implements RC SEND/RECV with
registered pools, CQ polling and a TCP QP exchange. This is a carrier to review,
not the new authority protocol. For revision 2 use connection-owned staging
buffers, fixed credits and authenticated QP/session binding. A successful CQE
releases only the matching outstanding WR under that QP incarnation. On errors
use only defined fields; on ambiguous teardown retain registered buffers until
provider-level drain or an actual fence. Never map live root/catalog storage or
application pages into peer-writable windows. First profile: **no one-sided
remote writes or exported rkeys**. A later one-sided bulk profile needs scoped,
short-lived registered windows and a proved invalidation/drain path before
reuse. An RDMA completion is not `Returned`, `STORED`, a frame verification,
or a committed application result. The control messages retain the same meaning
with a different data carrier.

### Implemented control ingress: `Returned` over TCP

The [return receiver](../../../crates/tidefs-delegation-rpc/src/lib.rs) accepts
one record on a fresh mutual-TLS 1.3 connection, ALPN `tidefs-return/1`.
The holder connects to the authority. Before listening for this return, the
authority must already know the outstanding recall and the exact client leaf
certificate registered for that cache-domain incarnation. A CA-valid node
certificate shared by several kernels is **not** a suitable incarnation pin.
Keys must not be copied to another live holder or paired with a rolled-back
state directory. Enrollment is not implemented here. Certificate validity is checked by TLS; expiry cannot
release a delegation. No 0-RTT or session tickets in this receiver.

The 108-byte record uses magic `TDRP`, major/minor `1/0`, type `0x0103`,
flags zero, header length 84 and body length 24. After that 20-byte prologue
come the pool ID, holder ID, holder incarnation, recall correlation, leader
term and configuration generation in envelope order. The body contains the
16-byte dataset ID and u64 grant serial. IDs are opaque bytes, integers are
little-endian. Correlation is a delivery round, **not** a grant ID: on leader
change, reissue the recall under the new term/round and have the retired holder
repeat its return. A duplicate cannot return a successor grant. Mode and root
are fixed by the original committed grant, not taken from a return message.

The receiver compares the full record to the expected bytes and requires TLS
`close_notify` after it. Closure alone is never a return. A qualified return
can be matched against the current recall before replicated application; this
network component never changes ownership. Run it outside the consensus apply
loop with its own deadline and worker credit. One connection per return is a
bounded control path, not the bulk data path or a throughput claim. The loopback
test covers two different holders with certificates signed by the same CA.
It does not establish that a real mount drained, enrolled its key correctly,
or committed the resulting handoff. RDMA transport binding remains separate.

### Implemented reservation apply and replay

The [authority table](../../../crates/tidefs-delegation-rpc/src/authority.rs)
projects **one dataset** from the pool's committed log. It accepts consecutive
indices with nondecreasing entry terms and configuration generations. A slot
unrelated to this dataset still advances the cursor. The pool applier supplies
the dataset's actual logical root at that position; a changed root while a read
reservation survives is an error, not a way to refresh the read grant. The
caller must halt on replay errors. Don't send an offer while replaying history.
Recover the entire prefix and establish current leadership before dispatch.

One queued writer, identified by its wait entry's index, stops new readers.
Up to 128 current reservations can still block it. Activation issues a distinct
write grant only when no row remains. The [queued-write RPC](cluster-protocol.md#queued-writer-and-holder-recall-poll)
marks conflicting grants for recall in the same commit that reserves the ticket.
Cancelling requires the ticket owner and exact ticket; it does not undo recalls.
The applied recall slot supplies its correlation, term and configuration. A
qualified return produces a proposal, without removing anything. Apply compares
the full proposal with the current closing row again. Two simultaneous returns
can apply in either order; replays, superseded rounds and stale-term deliveries
cannot release a different row. After a term or configuration change, reissue
outstanding recalls before accepting a new return. Local planning commands use
the prior applied index as a precondition. The [holder try-acquire RPC](cluster-protocol.md#holder-try-acquire)
instead records a per-incarnation attempt number in the committed table. An
exact retry can recover a grant only while that same reservation is open.

The `TDLG` v1 [log payload](../../../crates/tidefs-delegation-rpc/src/authority/log_record.rs)
is for framed **trusted committed input only**, not a third way to request a
release. The surrounding pool log must protect payload integrity and bind the
position, configuration, selected root and commit boundary. Only the leader
validates TLS; followers replay the same authenticated decision, not a new TLS
exchange. The integration test reconstructs the table from a complete local
file prefix with an outstanding reader, then exercises a term change. Neither
that file nor a single-node flush chooses a quorum or establishes leadership.

### Implemented authority-to-holder callbacks

`Voter::callback(scope, serial)` waits for a leader read barrier, then looks up
the exact applied row. An open row yields its offer and holder leaf. A closing
row can only yield its committed recall; after a term/config change, no callback
is available for that row until the new leader commits a fresh recall. A lookup
after release yields neither message. The barrier does not reserve the network
or keep the leader in office. A previously selected offer can arrive after
recall or return; the holder's retirement floor, not message arrival order,
prevents it from reopening the gate.

The [dispatcher and inbox](../../../crates/tidefs-delegation-rpc/src/control.rs)
use a fresh mutual-TLS 1.3 connection, ALPN `tidefs-grant/1`. The sender pins
the holder leaf **from the reservation**, not from the socket address. The
optional inbox must use the live holder's leaf (valid for server use); it checks
three distinct, separately enrolled callback-sender leaves. It takes the
authority ID and incarnation from this local roster, and the pool, dataset,
holder and holder incarnation from the live gate. Operating a voter, receiving
returns, or chaining to the same CA is not callback authority. TLS identifies
a trusted, non-Byzantine sender; it does not transmit a quorum certificate.
A holder without an inbox needs no inbound trust roots or listener.

The `TDRP` 1.0 header names the dispatching authority. Its body names the target
holder (16 bytes), holder incarnation (u64), dataset (16 bytes), and grant serial
(u64). Recall, type `0x0102`, ends there (132 bytes total); the header carries
the exact pending recall round, term and configuration. Offer, type `0x0101`,
adds a mode byte (`1` read, `2` write), a u64 view index, and a 32-byte root
(173 bytes total). Offer correlation repeats the view index; the envelope term
and configuration describe the applied lookup, not a new grant. The inbox
requires exactly one whole record and TLS `close_notify` before changing the
gate. A sender's successful flush is not acceptance. A recall with pins closes
admission and reports draining locally. Retry the recall after drain to obtain
a return permit; only a separate authenticated return and committed release
can unblock a conflicting writer. Callers supply bounded connection workers,
deadlines, and retry scheduling; the library does not start a fleet service.

### Implemented holder gate and return sender

The [holder](../../../crates/tidefs-delegation-rpc/src/holder.rs) takes control
events from a caller trusted to supply **committed** offers and authenticated
recalls. The assignment binds a dataset, immutable grant identity, mode and
initial view. Read-only grants can keep that view; an exclusive writer must
resolve its current state and pending results, not serve its initial root as
current after a write. A reader can pin up to 128 operations; a writer admits only one use at a time. Each successful
admission yields a non-copyable token: only explicit completion on its originating
holder consumes the pin. Dropping a token, timing out or losing a worker leaves
the grant pinned. An adapter must complete after its **last** visible or device
side effect, not when it posts I/O. The two-sided staging lane below and the
[inline write path](cluster-protocol.md#implemented-inline-volume-writes) use
this gate; the stock mount does not.

Recall advances the retirement floor under the same lock as admission. The
holder can return an older grant while a strictly newer grant has active uses;
it cannot return the grant backing those uses. A return permit retains its exact
RPC record for retry, and sends only after verifying the authority name, leaf
pin and protocol on a fresh mutual-TLS connection. Socket I/O holds no gate lock.
Sending is not authority-side receipt, much less a replicated handoff. The
[voluntary return RPC](cluster-protocol.md#voluntary-return-with-a-committed-receipt)
lets a holder request its own recall and recover a committed release index.

Startup exclusively creates and syncs a once-only marker for the full scope,
then syncs its existing parent directory before exposing the holder. A second
startup under that scope refuses even after a clean stop. All activations must
use the **same private, durable directory**. Never delete an outstanding marker
to clear a refusal. A new incarnation needs a separately registered credential;
it does not discharge the old reservation. This policy trades availability for
safety rather than restoring unknown in-flight uses. It does not survive cloning
or rolling back the host and keys, prove filesystem barriers on target hardware,
or provide an external fence. Provisioning must budget markers across incarnations.

### Implemented read-only volume cache

The [delegated volume read](../../../crates/tidefs-delegation-rpc/src/cache.rs)
serves a synchronous caller's byte buffer. Before looking in the cache (including
for an empty request or a hole), it takes an operation pin on the read grant and
checks the pool, dataset and logical read-map digest. A writer's initial view is
not a current read grant. The authority must supply the digest for its committed
applied index; a local member digest is not evidence that the index committed.

The [map projection](../../../crates/tidefs-local-member/src/volume_projection.rs)
is available only from a recovered volume. The BLAKE3 preimage is the ASCII tag
`TIDEFS:VOLUME:READ-MAP:v1` followed by NUL, the 16-byte pool and dataset IDs,
u64 capacity, u64 allocated chunk count, then `(u64 ordinal, u64 frame version,
u32 payload length, 32-byte frame digest)` for each allocated chunk in ascending
ordinal order. Integers are little-endian. All entries use the existing raw
volume data object and format-1 chunk geometry. The pool recovery walk checks
frame identities and lengths; capacity and absent entries determine holes.
Unlike the physical pool root stamp, this identity excludes member addresses,
allocator state, and unrelated datasets. It is not a pool checkpoint.

`run_member_read_device` can serve the 32 KiB inline volume from an already
recovered member projection. Before starting ublk it checks the pool, dataset,
capacity and logical digest against the proposed read offer; the client and
holder must also accept that exact installed offer. On each read the cache
checks the grant and projection and publishes under the holder gate. A miss
reads the member, never a voter or an RDMA peer. Recall and consumer teardown
follow the same device path as a peer reader.

This selects a replica; it does not create one. A member generation and a Raft
log index are different clocks. The carrier test deliberately aligns frame
versions for one write, then rejects a second member containing the same bytes
with different frame versions. This does not import an arbitrary member root,
replicate future writes to the member, or add a named-volume attach command.

The cache retains at most 32 immutable, verified frame payloads, keyed by pool
and full `FrameRef`. A miss reads and verifies the whole member frame. A staged
range (at most 128 KiB) and any fills remain private. Under the same holder lock
that closes admission on recall, publication rechecks the grant and view, installs
the fills and copies the result. If recall wins, it does neither. No device I/O
runs under this lock. Discarding a private result after synchronous I/O drains is
safe; dropping an unresolved device operation is not. Cached bytes can outlive
their grant, but every later lookup must independently resolve its current map.
This covers neither a guest buffer delivered asynchronously nor kernel cache hits.

The [remote read path](cluster-protocol.md#authenticated-reads-and-sparse-cache-fills)
uses the same final publication gate and payload slots. For the inline volume
it can retain one complete checked sparse map, so both a data hit and a hole
can be served without asking the authority while the read grant is live.

### Two-sided staging and the local RC pair

[`tidefs-rdma-stage`](../../../crates/tidefs-rdma-stage/src/lib.rs) posts one
4096-byte canonical frame per work request. `Lane::local_pair` constructs both
queue pairs in the same process, on port 1 of the first verbs adapter and GID
index 0. This constructor does not accept a peer-supplied QP number, address
or rkey. Both endpoints are local. No fallback substitutes a
TCP send, and neither posting nor send completion is an application receipt.
The optional `verbs` feature requires real provider headers and linkage; when
it is off, there is no native staging API.

Each lane has its own QP, completion queue and registered frame. It admits
one outstanding signaled SEND or one RECV. No caller buffer is registered;
the receiver posts into private staging. Both ends take a read-grant pin and
derive the expected frame from a recovered volume map matching the grant's
pool, dataset and root. The sender checks all canonical bytes before posting.
The receiver verifies them after completion and rechecks the grant under the
admission lock before copying payload to the caller. A short frame or bad
digest leaves the destination unchanged. Recall may discard a completed fill:
local DMA quiescence permits releasing its pin, not publishing the old answer.

To publish a receive, the actual CQ must report success for the local QP, the
unique pending work ID and its operation. One request at a time and a private CQ avoid cross-lane
completion attribution. Work IDs never wrap. An empty poll changes nothing.
An ambiguous post, CQ failure, inconsistent completion or dropping a pending
lane retains the pin, buffer, memory registration and provider dependencies.
No success is inferred from timeout, QP teardown, process restart or a later
completion. Up to 16 live **or quarantined** native endpoints can be allocated
per process; exhausting that budget refuses new lanes. This trades availability
for safety. There is no administrative unfence and no evidence that a stopped
process has drained a device.

A peer receive can instead be explicitly discarded. `discard_receive` consumes
the flight and requests `IBV_QPS_ERR` on its dedicated queue pair. This does
not release the pin. The discard observer accepts `IBV_WC_WR_FLUSH_ERR` for
its own QP and work-request ID, or a matching receive success that raced the
flush. It does not read error-WC opcode or length, copy bytes, or reuse the
QP. An empty poll changes nothing. A mismatched completion, a failed QP
transition or a failed CQ poll retains the pin and staging. After a definite receive post, a fetch deadline or a failed TLS readiness
write requests a local flush and returns a `ReceiveError`. If the transition
succeeds, `into_parts()` supplies the error and a discard-only observer. The
caller can fail the read and retain the observer. `wait_until` borrows it:
a second deadline leaves the same completion queue available for a later
poll. The discard cannot publish bytes or resubmit work. An error without
an observer is not evidence that the grant drained. See the [five-guest source-loss check](five-guest-rxe.md#stop-the-source-before-its-send).

To check a Linux RXE memory-registration refusal, run the prebuilt `tidefs-rdma-stage`
verbs unit-test binary in a disposable guest with an active port. Set the test
process's locked-memory limit to zero and remove `CAP_IPC_LOCK`; do not change
the host limit. Run `--ignored --exact tests::rxe_reports_memory_registration_denial_without_consuming_slots`.
The caller must see `EPERM` on all 17 opens, not `EIO` or exhaustion of the 16
local slots. This is a failure before any work request, not permission to retry
an ambiguous post. Providers that supply no registration errno still report `EIO`.

`cargo test --locked -p tidefs-rdma-stage --features verbs` exercises actual
holder gates and recovered frames with **scripted** completions. The separate
native provider check is opt-in and fails, rather than passing on a missing
device:

```sh
cargo test --locked -p tidefs-rdma-stage --features verbs --lib \
  tests::native_provider_transfers_frame_and_recall_waits_for_matching_receive \
  -- --ignored --exact
```

On the development Mac the native shim compiled against the installed SDK and
linked `librdma`. The provider enumerated zero HCAs; the explicit check failed
at open with `ENODEV`, before registration or transfer. The same test passed
on Linux RXE in the guest described below: the receive published the expected
bytes under a live read grant and refused publication under recall. The shim
uses no one-sided operations and registers only its own staging memory, not
caller, guest or FPGA pages.

### Authenticated, single-frame peer queues

[`Endpoint::open`](../../../crates/tidefs-rdma-stage/src/peer.rs) allocates a
fresh Ethernet RC queue for one frame and one role: source or sink. The caller
supplies the local and expected peer GIDs from trusted configuration. The
first device, port 1, GID index 0, hop limit 1 and MTU 256 are fixed. The shim
uses a fresh 24-bit PSN, accepts no remote virtual address or rkey, and grants
no remote read or write access to its memory region.

The authority supplies an ordered `ReadPair`: after a leader read barrier, the
applied table must contain both exact, open read offers, with different holder
IDs and certificates and the same logical root. Each endpoint checks its own
holder, pins its live grant, resolves the frame from its recovered map, and
keeps the pin across setup. A past `ReadPair` does not reopen a returned grant.
Readers can obtain the pair independently through the
[voter lookup](cluster-protocol.md#reader-pair-discovery). Each needs its own
grant, the other reader's identity and incarnation, and a matching local map.
The lookup does not provision fabric addresses or install the other grant.

1. The sink opens a mutually authenticated TLS 1.3 stream with ALPN
   `tidefs-rc-frame/1`. It verifies the source name and pinned leaf. The source
   verifies the sink leaf. Each 64-byte `TDRS` descriptor commits to the
   ordered grants, enrolled credentials, applied views and frame identity;
   it also carries the sender's GID, QP number and PSN. Neither side configures
   its queue with an unverified peer descriptor.
2. The source verifies the plaintext canonical frame, derives a single-use
   ChaCha20-Poly1305 key with the TLS exporter and the hash of both descriptors,
   then seals the entire 4 KiB frame. The detached tag goes over TLS. Only one
   frame is ever sealed under that key; the nonce is fixed for that single use.
   There is no session resumption, early data, or plaintext fallback.
3. The sink verifies the source's response and authenticated end of stream,
   configures its QP, and posts into private memory. Only then does it echo
   the descriptor hash as `Ready` and send its TLS close notification. The
   source posts the ciphertext only after reading an exact `Ready` and clean
   end of stream. Configuration, `Ready` and even local send completion are
   **not** evidence that the peer accepted the payload.
4. Only a matching successful full receive completion allows decryption. The
   receiver checks the AEAD tag, verifies the canonical frame and rechecks the
   holder's read gate before publishing. Any ambiguous post or abandoned
   pending receive keeps its registered memory and grant pin quarantined. A
   sink that loses `Ready` after a definite post can drain its own receive
   as described above; it cannot infer what the source received.

`peer::tests::one_frame_tls_binds_both_readers_route_and_session` uses real
TLS connections, two independently enrolled holders and scripted queues. It
checks both a pre-post refusal and loss of the TLS write side just after the
receive post, a misconfigured GID, an unrelated CA-valid certificate,
ciphertext carried over from a previous connection with identical descriptors,
and recall before publication. `PeerFrame.v` checks the one-send ordering rule;
it assumes correct peer behavior and authenticated sessions. The three-voter
socket test checks that recall prevents the authority from issuing the pair.

The opt-in native gate runs the same endpoint API over two device queues on one
host, not across a network of machines:

```sh
cargo test --locked -p tidefs-rdma-stage --features verbs --lib \
  peer::tests::native_authenticated_queues_deliver_one_frame -- --ignored --exact
```

Both opt-in gates ran on an isolated ARM64 Linux `7.3.7+deb14-arm64` guest
with `libibverbs1` and `ibverbs-providers` `44.0-2`. The only provider was
`rxe0`, over a guest-local `dummy0` interface. To repeat, use a disposable
guest with those drivers, the verbs development headers and a writable local
filesystem. Bring up loopback and an addressed dummy interface, load
`ib_uverbs` and `rdma_rxe`, and run `rdma link add rxe0 type rxe netdev dummy0`.
Check that `rdma link` reports the port active and that the test process can
open `/dev/infiniband/uverbs0`. Run each exact test above and require **one
passed**, not just a successful command with zero matching tests.

The first run rejected the RXE receive as `UnexpectedCompletion`. RXE sets
the GRH flag on successful user receives, including RC receives. For its RC
queues the shim now accepts either zero flags or GRH alone; it neither skips
bytes in the frame nor accepts immediate data or remote key invalidation.
An authenticated transfer on fresh queues delivered the checked payload. On a
second transfer the source reaped its send before the sink polled. Recalling
the sink then blocked its return until it reaped the receive, and the staged
bytes never changed the application buffer. Both tests passed on three fresh
guest boots.

These are real userspace verbs calls and Linux software completions, with
both endpoints in one process. They do not qualify physical RNIC DMA, two
hosts, interoperability between RNICs, device reset, error flush, or fencing
after a process dies. There is no automatic RDMA transport selection in the
TCP inline-volume read path.

### Filling the inline cache from another reader

`Endpoint::open_inline` binds one allocated frame in the 32 KiB volume to an
endpoint's live read grant. The sender and receiver each obtain the ordered
pair from a voter and check their own local map. The receiver can fetch just
the map: a zero-length `Client::prepare_read`, published into an empty slice,
verifies all allocated references but requests no frame bytes. A hole has no
frame to transfer. A cached frame alone is not evidence of its position in a
new root.

`send_cached` rebuilds the canonical frame from the sender's verified cached
payload and checks the full reference before using the authenticated queue.
On a matching full receive, the receiver decrypts and verifies the frame.
While holding the cache lock, it checks the read grant and performs both the
application copy and cache insertion. If recall wins, it does neither. A
receive completion cannot replace the logical map. Installing a new checked
map can make an unchanged immutable frame usable again without a payload RPC.

To run the process test in the disposable Linux RXE guest described above:

```sh
export TIDEFS_TEST_LOCAL_RC_GID=$(cat /sys/class/infiniband/rxe0/ports/1/gids/0)
cargo test --locked -p tidefs-pool-log --features native-peer-tests \
  --test socket_quorum -- --ignored --exact \
  process_trio::peer_cache::discovered_peer_fills_cache_and_recalled_receive_cannot_warm_it
```

On three fresh guest boots, a writer committed a 4 KiB block. A source
process fetched its frames; a separate receiver fetched only the map. The
first RXE transfer supplied the expected bytes and a subsequent cache hit.
On the second, the source completed its send before the receiver was
recalled. The receive left the destination untouched, and a fresh reader grant
still missed that frame. After a later write changed another frame, peer setup
refused the stale map. Refreshing only the map made the original frame a hit.

This test uses three voter processes and two reader processes in **one Linux
guest**, with one software RXE device. It does not measure bandwidth, qualify
an RNIC or a second machine, or connect this path to an ordinary mounted read.
The caller still selects the peer, socket and fabric addresses.

### On-demand frame selection

`DemandPeer::fetch` names a frame by its ordinal in the receiver's verified
inline map. Under the existing pinned TLS session it sends a 16-byte request:
`TDFQ`, version 1, three zero bytes, then a little-endian `u64` ordinal in
`0..INLINE_CHUNKS`. The source checks the sink leaf and bounded selector, looks
up the ordinal under its own grant and map, and verifies the cached payload.
The demand transcript binds the selector to both grants and the frame's
identity. It cannot be substituted for scheduled queue setup. During preparation,
`prepare_send_with` can call a loader once when the map names a frame but
its payload is absent. `Client::warm_inline_frame` checks that exact reference
against the source map and reads the frame through the source holder's voter
RPC. A hole, corrupt payload, wrong view or closed grant is not a cache miss.
Loader success alone is not data: the source re-encodes the verified cache
entry under the grant before it sends its reply. The peer TLS connection
carries only setup; a send still requires the receive-ready transcript.

The optional pool-log `delegated-frame-source` feature serves a request without
an owner-supplied payload callback. `IncomingDemand::accept` checks the
provisioned sink leaf, reads the bounded selector and route header, and
retains that TLS connection. `FrameSource::start_send` then looks up the current
pair, even if the frame is already in the source cache. The request must match
both leaves and the route context of that pair. Only a verified cache miss can
load the selected frame from the voter that supplied the pair. `NoPair { voter }`
identifies the voter whose authenticated reply found no matching pair.
`Lookup` instead reports a failed check or an inconclusive round, including
a timeout. Neither path attempts a frame transfer or releases a grant.

A successful post returns the ordinal, voter and the live SEND handle, not a
receipt. The owner calls `wait_send_until` on that handle. If the time budget
expires, the owner can wait again on the same queue without sending another
frame. Recall still waits for the matching local completion. Dropping the
pending handle or seeing an ambiguous completion quarantines the resources;
neither permits the grant to return. A matched local send completion is not
a remote receipt.

The demand setup has a bounded allowance for up to three pair lookup rounds
and one voter read (12 seconds beyond the original 3-second handshake budget).
It does not extend the allowance on partial progress, restart a transfer, or
release a posted operation on timeout. The owner still provisions and bounds
the listener and supplies a blocking worker; this is not a network daemon.

The local holder lock orders recall against the provider's final queue post.
If recall wins, the lane releases its never-submitted pin without invoking the
provider. If the post wins, completion must still drain it; an ambiguous post
quarantines the lane. No voter call, TLS exchange or completion wait holds
that lock. There is no implicit
payload fallback or retry of ambiguous verbs work. Interrupted TCP reads and
writes may retry the same syscall under the original absolute deadline.

`Client::locate_read_pair` starts at a configured voter slot and visits each
slot at most once. Connection loss, timeout or an incomplete stream can move
the same read-only lookup to the next slot. Each attempt has its own deadline,
TLS checks, correlation and quorum barrier; an explicit local permission or
decoding error ends the pass. `locate_read_pair_outcome` returns the answering
slot with `Some(pair)` or `None`. Both are final for that call; an interrupted
round is neither. `locate_read_pair` maps checked absence to `PermissionDenied`
for callers that require a pair. This API never submits or
retries a verbs operation. The [five-guest check](five-guest-rxe.md) exercises
it during a single block read interrupted between frame transfers. The
[Linux block-device variant](five-guest-rxe.md#stop-the-leader-during-a-linux-direct-read)
checks the same cut through `O_DIRECT`, then holds the writer behind a live
consumer even after the device disappears. A separate
[ordering](five-guest-rxe.md#stop-the-leader-with-a-receive-outstanding) stops
the leader after the sink posts a receive but before the matching source send.
A definite late completion can retire that receive without installing its frame.

An already attached reader treats an interrupted pair lookup as a failure
of that frame request, not a recall or a checked absence. It does not dial
the source. If the required frame is still missing, the block read fails
without publishing a prefix. A later request rechecks the grant and cache;
a cold retry needs fresh discovery. This rule does not cover authentication
or decoding errors, errors on the peer connection, or an outstanding receive.

### RXE across two Linux kernels

The [two-guest check](two-guest-rxe.md) places the receiver on a second guest
with its own storage, userspace keys and RXE device. It exercises a remote
cache fill and a writer waiting for that receiver's return. The three voters
remain on the source guest; this is not a three-host consensus test.

### Receiver death during recall

The writer must wait for the **receiver's committed return**, not the sender's
return. To reproduce the crash check with canonical member stores, use the
same RXE guest and `TIDEFS_TEST_LOCAL_RC_GID` as above:

```sh
cargo test --locked -p tidefs-pool-log --features native-peer-tests \
  --test socket_quorum -- --ignored --exact \
  process_trio::peer_cache::receiver_crash::dead_receiver_does_not_release_even_after_cold_replay
```

Both runs use a quorum-witnessed frame from a written 4 KiB block. The source
negotiates the transfer but deliberately withholds SEND after the sink posts
its receive. The sink times out with its destination unchanged and a discard
observer still pending. A writer queues, the sink observes `Draining`, and the
source returns its grant. In the control, the sink polls the RXE flush
completion and returns. The same queued writer then commits a write. In the
crash run, the receiver gets `SIGKILL` instead. Its existing state directory refuses a
same-incarnation restart. The surviving majority, then all three voters
reopened on their original stores, report `Waiting` for the same ticket.
Cancelling the ticket succeeds, but a fresh write acquisition reports `Busy`.

The receive was outstanding **at the holder gate**; the provider may already
have queued the flush completion. The test does not observe DMA after process
death or prove that device teardown fenced the receiver. A lost holder can still block writers
indefinitely. Do not remove its activation marker to fabricate a return.

## Sources, evidence and integration order

The [Raft extended paper](https://raft.github.io/raft.pdf) (§§5–8) governs replicated decisions. [RFC 8881 §10.4](https://www.rfc-editor.org/rfc/rfc8881.html#section-10.4) distinguishes recall and return; its lease-expiry policy is **not** adopted.
[Capabilities in CephFS](https://docs.ceph.com/en/latest/cephfs/capabilities/) distinguishes cache, read, write and buffer
rights; a whole-dataset baseline avoids claiming its fine-grained concurrency.
[RFC 8166 §§2–3](https://www.rfc-editor.org/rfc/rfc8166.html#section-3.3) describes data placement and transport credits; we do not claim
RPC-over-RDMA wire compatibility. The rdma-core [ibv_poll_cq(3) contract](https://github.com/linux-rdma/rdma-core/blob/master/libibverbs/man/ibv_poll_cq.3)
specifies the fields valid on failure. These precedents do not prove TideFS.

Implementation order: (1) check the holder's recall-before-offer, active-use
and replay rules; (2) compose with the committed reservation table and recoverable
client incarnation; (3) bind RPC identities and exercise lost, reordered and
duplicate messages over real endpoints; (4) connect a mediated cache/replicated
operation path; (5) qualify verbs teardown and the originating kernel gates.
Acceptance requires at least two active readers, an exclusive writer handoff,
recall during an in-flight read/write, leader loss before reply, and delayed
data or DMA after reconnect. A protocol proof is not a mounted-cluster, RNIC,
independent failure-domain, or power-loss result.

The [executable delegation model](../../../proofs/cluster-delegation/README.md)
covers the holder gate and committed reservation rules. It does not yet compose
independent endpoints into a proof about a live cache or replicated carrier.
