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
