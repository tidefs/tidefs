# Verified TideFS: design proposed for owner review

**Decision requested:** approve or amend [requirements revision 2](requirements.md), which adds the integrated-product acceptance conditions to revision 1 (`79260823`). Approval sets the requirements baseline. It does not publish this proposal, authorize implementation, or assert that proofs or measurements exist. This change is local and unarchived. The README remains the authority for claims about the existing repository.

## Context and scope

Treat the old TideFS as a collection of difficult histories. Start the new design at what Linux callers can see, then trace each guarantee down to a storage or protocol event capable of making it true. Local operation must not require a cluster. Userspace serves host files through FUSE, host volumes through ublk, guest files through virtiofs and guest volumes through vhost-user-blk. These interfaces are not interchangeable. The native kernel path must be able to operate without a userspace storage daemon. The FPGA performs a specified storage role; it is neither a FUSE adapter nor an independent consensus voter.

## When the integrated product is done

**TideFS is done when an operator can install one version, create a pool, use its files and volumes from every required interface, survive the failures promised for that deployment, and independently reproduce the evidence for those guarantees.** A design, pilot mount, passing unit suite, or simulated FPGA is not that product.

| Required access path | Filesystem | Block volume |
|---|---|---|
| Native Linux kernel | VFS/kmod mount | Native kernel block device |
| Linux host with userspace backend | FUSE mount | ublk device |
| VM guest with userspace backend | virtiofs mount | virtio-blk device via vhost-user-blk |

Use the same pool, object identities, on-media format, ownership rules and recovery logic across these paths, locally and with clustered backing. The interfaces need not have identical optional features. A required cell cannot be completed by marking it unsupported. Demonstrate handoff of the *same* dataset or volume across paths after a clean detach and fence; do not convert the data or require simultaneous writable attachment. Make `tidefsctl` report the actual owner, generation, capacity and any refusal throughout.

Whole-product acceptance requires **all** of the following on the same release:

- **Correct service under load and failure.** Mounted applications observe the approved namespace, open-handle, concurrency and sync rules. Block consumers observe the approved byte-range, flush, FUA-equivalent and reset rules. A successful durability acknowledgment survives its named fault envelope, including interruption during recovery. Outside that envelope, detect and report failure; never silently return stale or corrupt data as good. Exercise the full operator lifecycle, including snapshots/rollback, capacity exhaustion, scrub/repair, member replacement, rebuild and safe ownership transfer.
- **Working gateware, not just an interface for a future card.** The software-only configuration passes. With the card enabled, a real storage operation uses the released bitstream and returns the same defined result as the software participant. A mismatch or reset in flight cannot create a false persistence receipt or a late DMA write into reused memory. A local receipt is still not a cluster commit. Hardware is optional to deploy, mandatory to finish.
- **Verification and performance tied to what ships.** A clean build rechecks the approved software, protocol, recovery and circuit proofs for the exact configurations. Name the trusted kernel, compiler, device, bridge and board-shell assumptions. Validate them at the real boundaries, including multi-node fault domains and the physical board. Run workloads against performance and resource budgets agreed **before** the acceptance run; publish achieved results under the same durability semantics. A missing proof, skipped required path, unexercised hardware assumption or missed required budget keeps that release open.

## Cumulative milestones

These are exits for the future integrated implementation, not instructions to start it. Only M1 is a design milestone. **Useful implementation validation waits for suitable hardware.** Until the owner has it, keep target runs, board work and acceptance claims on hold; design review and structural document checks do not substitute for them. The FPGA target is a reference, not a purchase decision. When different hardware becomes available at different times, validate only the paths it can exercise; the rest stay open.

| Milestone | What is added | Observable exit |
|---|---|---|
| **M1 — Agree the surface and boundaries** | Finish review of FUSE/kmod application histories, host/guest volume and filesystem contracts, the canonical frame and receipt ABI, failure envelopes and bounded FPGA role. Identify what stock FUSE cannot enforce and which profile needs originating-kernel support. | The owner approves the requirements and scope; each required path has a success history, a failure history and an acceptance method. No implementation evidence claimed. |
| **M2 — First durable operation on the permanent core** | Use the selected proof boundary, canonical frames, actual local root publication and final object identities. Exercise an actual mounted file replacement and a volume write/flush. Include the first software/circuit correspondence check for the frame participant rather than leaving tooling integration to release. | A power interruption after the acknowledged barrier, then another interruption during recovery, preserves the promised name and bytes on reopen. A read of a deliberately corrupted frame fails explicitly. Retain the media and histories as regression inputs. |
| **M3 — Native and userspace host paths** | Add both native kernel paths and both host userspace paths to the same core, plus local pool/device/dataset lifecycle. Do not fork the allocator or recovery algorithm by adapter. | A FUSE-created dataset reopens natively; a native-written volume reopens via ublk. Verify readback after flush, old-handle identity through rename, no false success on server loss, and honest status during replacement/rebuild. |
| **M4 — Guest access to those same objects** | Attach the existing filesystem through virtiofs and the existing volume through vhost-user-blk; add guest memory lifetime and reset handling, not a new storage format. | A real guest syncs a file and flushes a volume. After guest reset and fenced detach, host paths recover the promised state. A late completion cannot reach the next guest attachment. |
| **M5 — Clustered ownership and recovery** | Replicate the same logical operations, data and results. Add quorum commitment, fencing, replay and reconfiguration without changing what the clients mean by success. | On independent nodes, fail an owner after commit but before reply, retry, and transfer ownership. Observe no duplicate mutation, stale writer or loss of acknowledged data; isolate a minority and show it cannot commit. Re-run the interface matrix with clustered backing. |
| **M6 — Physical FPGA integration** | Add the hardware implementation of the M2 frame/receipt role alongside its software twin. This track may run in parallel after M2 when the board is available; M3–M5 do not depend on the card. | On the target board, the real storage path agrees with software on valid, corrupt, queue-full and reset-in-flight cases. Verify DMA quiescence, timing/resource limits and a mixed software/card cluster. Neither simulation nor a hash-only board demo clears this exit. |
| **M7 — One reproducible release** | Integrate the accepted configurations, installation and recovery instructions, proofs, workload results and pinned artifacts. | A second operator can start from the release, reproduce the six-path matrix and critical fault histories, and match the evidence to the binaries/modules/bitstream tested. All earlier exits still pass; no missing interface is waived by another passing. |

**No planned rewrite between milestones.** Keep the M2 conformance histories, media images, codecs, receipt meaning and rejection cases as inputs to every later milestone. The local and clustered commit mechanisms may differ internally; neither may reinterpret a prior acknowledgment. If a counterexample invalidates an approved boundary, stop that claim, report the smallest correction and its compatibility impact, and return a changed requirement to the owner. Do not silently replace the core, move the acceptance target or defer verification to a final rewrite.

## Decisions and alternatives

1. **One meaning, different ports.** Use Rocq as the owner of the service semantics; use Verus for the software core and Kôika for the hardware participant. Require explicit refinement between them rather than treating similar source definitions or passing example traces as equivalence. Treat the cross-tool trust boundary as an M2 exit check, not as a plan to replace the toolchain later. See [software and refinement](software-and-refinement.md) and [proof and release obligations](assurance.md).
2. **Model the Linux surface before implementing a storage engine.** The first reference profile allows one writable kernel attachment, with named limitations. Native or matched host/guest extensions can target stronger whole-call and multi-client semantics. Do not promise those on unmodified FUSE if the daemon cannot see the event it must enforce. See the [milestone entrypoint](surface-review.md), [profile selections](mounted-profiles.md) and [adversarial review](surface-audit.md).
3. **Make acknowledgment precise.** A visible rename and a recoverable rename are different claims. Propose recovery of a rename as one whole namespace transaction; file-content sync does not itself persist its parent name. Start with stable-on-mutation as the simple realization, then compare batching at the same acknowledgment boundary. Worked example: [replace an existing file while a reader holds it open](surface-histories.md).
4. **Separate local persistence from cluster commitment.** A local pool publishes a copy-on-write root after its dependencies are stable. The cluster commits a deterministic logical entry, including data availability, on a quorum; it never votes on a local disk address. A stale kernel cache or live DMA mapping is not fenced by electing a leader. See [pool recovery](pool-recovery.md), [cluster protocol](cluster-protocol.md) and [guest interfaces](guest-interfaces.md).
5. **Choose a bounded FPGA role instead of putting the whole filesystem on a card.** Verify a canonical frame and join that result with a trustworthy local storage receipt. A software twin implements the same role. A whole-voter FPGA would also need persistent term/log state, membership, network authentication, physical I/O fencing and a distinct failure domain; it cannot inherit those properties from this circuit. The board is optional for an individual deployment, but implementing and validating that role on physical hardware is mandatory for the finished product. See the [FPGA design](fpga-participant.md) for descriptor formats, finite resources, backpressure, DMA/reset and acceptance.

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
| R22 | [Host ublk adapter](software-and-refinement.md) | A recycled queue tag cannot cause a restarted backend to replay a write or complete it against another volume. |
| R23 | [Integrated acceptance and milestones](#when-the-integrated-product-is-done) | A release with green software tests but no on-board gateware result is not done. |

## Risks, sequencing and adoption

The main risks are whether the originating kernel can enforce the chosen operation boundaries, whether each port's storage and DMA really satisfy the assumed fences, and how much trust remains in the cross-tool bridge. Narrow a port's claim when the argument fails; do not lower the common contract silently. Use the cumulative milestones above; [release evidence](assurance.md) attaches to the exact integrated configuration, not to an earlier development build.

There is no code or media migration in this proposal. Use fresh formats and distinct experimental pools for subsequent work. Do not expose old media as writable new-format storage, modify the current product contract by implication, or merge the OpenSpec change into accepted specifications before owner review. If the owner changes a requirement, revise the named row and its dependent design sections, repeat the relevant audit and identify the new approval revision.
