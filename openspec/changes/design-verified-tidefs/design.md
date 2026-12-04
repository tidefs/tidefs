# Verified TideFS: design proposed for owner review

**Decision requested:** approve or amend [requirements revision 1](requirements.md), first committed at `79260823`. Approval sets the requirements baseline. It does not publish this proposal, authorize implementation, or assert that proofs or measurements exist. This change is local and unarchived. The README remains the authority for claims about the existing repository.

## Context and scope

Treat the old TideFS as a collection of difficult histories. Start the new design at what Linux callers can see, then trace each guarantee down to a storage or protocol event capable of making it true. Local operation must not require a cluster. A userspace backend can expose a guest filesystem through virtiofs or a guest volume through vhost-user-blk. These interfaces are not interchangeable. The native kernel path must be able to operate without a userspace storage daemon. The FPGA performs a specified storage role; it is neither a FUSE adapter nor an independent consensus voter.

## Decisions and alternatives

1. **One meaning, different ports.** Use Rocq as the owner of the service semantics; use Verus for the software core and Kôika for the hardware participant. Require explicit refinement between them rather than treating similar source definitions or passing example traces as equivalence. A single proof environment remains an alternative if the cross-tool trust boundary proves unacceptable. See [software and refinement](software-and-refinement.md) and [proof and release obligations](assurance.md).
2. **Model the Linux surface before implementing a storage engine.** The first reference profile allows one writable kernel attachment, with named limitations. Native or matched host/guest extensions can target stronger whole-call and multi-client semantics. Do not promise those on unmodified FUSE if the daemon cannot see the event it must enforce. See the [milestone entrypoint](surface-review.md), [profile selections](mounted-profiles.md) and [adversarial review](surface-audit.md).
3. **Make acknowledgment precise.** A visible rename and a recoverable rename are different claims. Propose recovery of a rename as one whole namespace transaction; file-content sync does not itself persist its parent name. Start with stable-on-mutation as the simple realization, then compare batching at the same acknowledgment boundary. Worked example: [replace an existing file while a reader holds it open](surface-histories.md).
4. **Separate local persistence from cluster commitment.** A local pool publishes a copy-on-write root after its dependencies are stable. The cluster commits a deterministic logical entry, including data availability, on a quorum; it never votes on a local disk address. A stale kernel cache or live DMA mapping is not fenced by electing a leader. See [pool recovery](pool-recovery.md), [cluster protocol](cluster-protocol.md) and [guest interfaces](guest-interfaces.md).
5. **Choose a bounded FPGA role instead of putting the whole filesystem on a card.** Verify a canonical frame and join that result with a trustworthy local storage receipt. A software twin implements the same role. A whole-voter FPGA would also need persistent term/log state, membership, network authentication, physical I/O fencing and a distinct failure domain; it cannot inherit those properties from this circuit. The board remains optional. See the [FPGA design](fpga-participant.md) for descriptor formats, finite resources, backpressure, DMA/reset and acceptance.

## End-to-end decision trace

A caller writes a replacement, syncs its contents, renames it over a durable destination, then syncs the parent. The port translates the first operation without confusing its FD, open description and storage ID. Data frames are staged against trusted identity. The optional card verifies bytes; storage establishes local persistence. A local owner can then publish a valid root. A cluster additionally needs replicated log agreement, stable data on the acknowledging voters, and application of the entry. Only the relevant service barrier can discharge a client durability obligation. At each crash cut, recover from the last admissible dependency-closed state; an old reader either keeps its old object or loses its session, never silently switches objects. Use the same caller and fault model for the [performance comparison](performance.md).

## Audit from requirement to design and future evidence

| ID | Where the design answers it | Failure or observation that distinguishes a correct implementation |
|---|---|---|
| R01 | [Portable core](software-and-refinement.md) | A new port changes its queue layout, not the meaning of success. |
| R02 | [Linux surface audit](surface-audit.md) | A cached lookup can return without a callback; a split call can produce several. |
| R03 | [Guest filesystem contract](guest-interfaces.md) | Full ordinary queues must not prevent release of guest lookup references. |
| R04 | [Guest block contract](guest-interfaces.md) | A flush must cover a completed write on another queue; disconnect cannot authorize replay. |
| R05 | [Mount profiles](mounted-profiles.md), [local pool](pool-recovery.md), [cluster](cluster-protocol.md) | A local writer needs no peer. A clustered writer without quorum cannot report committed success. |
| R06 | [Abstract state](observable-filesystem.md), [semantic language](software-and-refinement.md) | Reusing an FD cannot confer authority over a recycled object ID. |
| R07 | [Protocol](cluster-protocol.md), [guest interface](guest-interfaces.md), [FPGA ABI](fpga-participant.md) | Reject an old-generation receipt even if the buffer address and length match. |
| R08 | [Persistent state and restart](pool-recovery.md) | Crash during recovery cannot produce a tree below an acknowledged floor as normal success. |
| R09 | [Membership and cache authority](cluster-protocol.md) | Partitioned former owner must not serve incompatible cached data after successor takeover. |
| R10 | [Application observation model](observable-filesystem.md), [cross-check](surface-audit.md) | A positional write on an append-open FD distinguishes the Linux profile from Issue 8. |
| R11 | [Durable replacement history](surface-histories.md) | Directory-sync success fixes the namespace transaction, not the identity of an already-open FD. |
| R12 | [Member and pool transitions](pool-recovery.md) | A copied-but-unpublished replacement disk must not let an operator import a second writable pool. |
| R13 | [Snapshots, clone and allocation](pool-recovery.md), [volume limits](guest-interfaces.md) | A clone write cannot overwrite data still reachable from its source snapshot. |
| R14 | [Integrity and repair](pool-recovery.md), [security domains](software-and-refinement.md) | No verified replica means explicit loss/refusal, not fabricated zeros; guest root is not host root. |
| R15 | [Software, kernel and ownership](software-and-refinement.md) | A canceled asynchronous write retains memory/authority until the underlying I/O actually drains. |
| R16 | [FPGA role](fpga-participant.md) | Reset after hashing but before media receipt must not produce stable success. |
| R17 | [Refinement architecture](software-and-refinement.md), [theorems and trust](assurance.md) | A verified source algorithm does not establish properties of a different netlist, wrapper or kernel config. |
| R18 | [Algorithms and target costs](performance.md) | A faster acknowledgment from RAM does not beat a slower persisted acknowledgment at the same service. |
| R19 | [Release gates](assurance.md) | A skip, stale bitstream, changed assumption or mismatched feature set blocks the affected release claim. |
| R20 | [Positive and negative histories](surface-histories.md), [model audit](surface-audit.md) | Killing a daemon cannot count as a host-power-loss test. |
| R21 | [Requirements and review boundary](requirements.md), [task state](tasks.md) | Local commits and schema validation do not change the approval state or authorize a push. |

## Risks, sequencing and adoption

The main risks are whether the originating kernel can enforce the chosen operation boundaries, whether each port's storage and DMA really satisfy the assumed fences, and how much trust remains in the cross-tool bridge. Narrow a port's claim when the argument fails; do not lower the common contract silently. Any *future* implementation should proceed from the selected application histories to the semantic interpreter/proofs, then local durable service, guest ports and cluster behavior. Exercise the bounded hardware role early against the same abstract interface. Require [matched performance and release evidence](assurance.md) before advertising a profile.

There is no code or media migration in this proposal. Use fresh formats and distinct experimental pools for subsequent work. Do not expose old media as writable new-format storage, modify the current product contract by implication, or merge the OpenSpec change into accepted specifications before owner review. If the owner changes a requirement, revise the named row and its dependent design sections, repeat the relevant audit and identify the new approval revision.
