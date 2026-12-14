# Recover one dataset without trusting its siblings

**Proposed cutover, not supported behavior.** Start with a fixed local Pool
of three distinct raw members. Create a one-copy filesystem and a two-copy
volume. Lose the disk holding the only copy of a file. The volume must still
open read-only at the right committed generation. The file must not return
zeros, older bytes or a clean scrub result. Reverse the policies and lose a
volume block instead. No part of this test authorizes a degraded writer.

This is the first concrete case of the [dataset placement contract](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md).
It exercises loss of one member after a completed publication. A simultaneous
loss and interrupted publication is harder: two survivors can agree and
still not know which Pool root won. Keep that distinction in the promise
and in the tests below.

## Bind the policy once and verify it at every use

The selected Pool root authenticates the catalog and its typed roots. Give
one catalog entry one materialized policy value, its source at creation and
a non-reusable revision scoped to the dataset ID. Retain the exact old value
while a snapshot, clone, log or migration needs it. A digest identifies a
value; it does not supply missing policy bytes. Decode bounded canonical
values before use. Reject duplicate IDs, duplicate definitions for a
revision, unknown required fields, unresolved references and overflow.

| Owner | Bind or check | Remove from the decision |
| --- | --- | --- |
| [Catalog](../../crates/tidefs-dataset-catalog/src/lib.rs) and [shared row decoder](../../crates/tidefs-dataset-catalog/src/catalog_wire.rs) | Resolve explicit or copied policy for the new ID. Bind name, kind, lineage and revision together. Check the same value after encode/decode. | Live inheritance by path, per-transport defaults, and inferring copies from sync mode. |
| [Pool root rows](../../crates/tidefs-pool-runtime/src/pool_root_wire.rs) | Join each typed root to its exact catalog ID, kind and policy revision under the selected Pool root. Preserve generation, key, digest and reservation. Check every retained binding before retiring a definition. | Looking up today's name to interpret an old root. |
| Filesystem, volume and log encoders | Inherit the verified binding along homogeneous immutable edges. At a boundary, bind the expected protection explicitly in the authenticated parent. Select the catalog change and initial typed root together. | A second freely editable policy in each leaf or log. |
| [Pool placement and strict lookup](../../crates/tidefs-local-object-store/src/pool/mod.rs) | Compare the expected binding with the [receipt](../LOCAL_DISTRIBUTED_RECEIPT_AUTHORITY.md), exact object, placement epoch, physical births and roles. Verify the actual assignment against that promise. | Treating a well-formed receipt as proof that the dataset asked for that layout. |
| [Scrub](../../crates/tidefs-pool-runtime/src/volume_scrub.rs), repair and retirement | Pin the selected view and policy, verify each actual target independently, and revalidate the exact source before installing a replacement. Preserve references held by other views. | `VolumeScrubPlacement::capture` choosing verification strength from `pool.redundancy_policy()` once per walk. |

**Identity and sharing.** Bind the required protection to the immutable
object identity, not just its payload digest. For a first implementation,
scope private keys by Pool, owning dataset ID, birth policy revision, object
kind and logical identity. Distinguish different immutable contents within
that scope. A retained reference carries its original scope across rename,
snapshot and clone. Reuse an existing object only after proving the actual
placement satisfies every referencing view and future repairs must do so
too. Otherwise copy under a distinct key or refuse before publication. A
repair may replace an authorized physical locator under the existing receipt
protocol. It must not change the required protection or let an old receipt
for equal bytes satisfy the new reference. Detect stale receipts even when
the target set did not change.

**Change the existing format in place.** Follow the [unreleased authority
rule](../UNRELEASED_AUTHORITY_POLICY.md#core-rule). Update the shared codecs,
[ordinary catalog join](../../kmod/src/ordinary/catalog.rs), [native publisher](../../kmod/src/ordinary/publish.rs),
[native block reader](../../crates/tidefs-block-kmod/src/ordinary_member.rs)
and [VFS readers](../../crates/tidefs-kmod-posix-vfs/ordinary_mount/envelope.rs)
together with userspace. A mode unable to honor a required binding must
refuse before exposing a mount or block device. Do not retry a failed parse
as a uniform Pool. Preserve supported uniform operations through the same
new path. No second decoder or persistent compatibility switch.

### Reserve the root policy without creating a filesystem

`pool create --no-mount` must leave enough information to [create a volume
first](../POOL_WIDE_REDUNDANCY_PLACEMENT_CONTRACT.md#place-a-volume-before-the-first-filesystem).
Putting the initial layout in a label would give scan and relabel a second
policy authority. Waiting for the first filesystem would lose the request
across export. Instead, select one definition for `ROOT_DATASET_ID` in the
first common catalog, before reporting Pool creation complete. Bind the
Pool GUID, reserved ID, revision, layout and origin. Use the same policy
encoding and selector as for later catalog changes.

Check one of two encodings in the shared catalog and typed-root join:

| State | Required evidence for the reserved ID |
| --- | --- |
| Deferred | The catalog explicitly reserves this definition. No `root` path, row using the ID, or typed root for it. No filesystem key needed to create an unencrypted block-only Pool. |
| Live | The reservation is gone. Exactly one filesystem row at `root` uses this ID and names its active definition. Its typed root agrees. |

Reject a missing definition, both encodings together, a mismatched root
or a return from live to deferred. Keep historical revisions distinct
from an active reservation. A deferred definition cannot satisfy a path
lookup, hold file data or authorize a mount. Only the Pool initializer
may start without a selected catalog. In [PoolRuntime::open](../../crates/tidefs-pool-runtime/src/lib.rs)
do not turn missing selection on initialized media into generation zero.
After interruption, establish the exact selection and finish the required
barriers or leave the Pool unavailable. Never supply a default on recovery.

Use the [filesystem owner's](../../crates/tidefs-local-filesystem/src/lib.rs)
existing checks for raw root slots, writable access and authentication of
named filesystems. In one publication consume the reservation, bind the
root policy and add the row and its first signed root. Read-only import
cannot perform this step. On an uncertain result reopen under the normal
selection rules. Never construct a filesystem from a policy alone.

The extra cost is a bounded definition and reservation at Pool creation
and, for an otherwise unpublished Pool, a common publication with its
barriers. A mounted create can select the live form directly. Pin the
definition once per selected view. Activation changes no child binding
and must not require rewriting child payloads. Measure cold creation,
activation and reopen as the catalog grows. Separate existing catalog
encoding and filesystem authentication costs from placement lookup.
Reject a design that walks all children for each new volume, opens a
remote filesystem to obtain a default or consults the parent on each I/O.

Cut before and after the first selector, then during activation with a
synced standalone clone. Check the exact source revision and private
receipts after recovery. Test a torn selection, a missing reservation,
a `root` row with a different ID and an explicit layout equal to the old
one. An existing child must retain its birth decision in every recovered
view that contains it. While deferred, refuse `root/copy` but allow
`projects/copy` under a verified named filesystem at `projects`.

### Discover the common decision without choosing a data layout

At `dd33a0697`, both the [userspace label decoder](../../crates/tidefs-types-pool-label-core/src/label_wire.rs)
and the [kernel decoder](../../kmod/src/kernel_types.rs) default to one
copy if the policy extension is absent. With the extension present they
accept only replicated and erasure layouts. [Scan assembly](../../crates/tidefs-pool-scan/src/lib.rs)
also uses `unwrap_or_default()` on the optional policy and can write the
assembled value back to labels. Removing the field or copying the root
filesystem's policy there would still give the Pool a data policy.

**Proposed encoding for the fixed local roster below.** Keep the extended
header, health fields, checksum boundary and ordered topology roster.
Use the extension presence bit at its existing position (compat bit 9).
Replace the four allocation-policy bytes at offsets 404–407 with a
bootstrap rule. For this case use `(2, 0, 0, 0)` to mean **the whole
listed roster carries the common decision**. The zeros are reserved and
must be checked. The rule has no width parameter: read member identities
from the verified roster. The two decoders above reject kind `2` as an
allocation layout. Require an incompatible feature for dataset-bound
placement as well; check it before admitting even a read-only owner.
Keep the existing label version. Do not retain a uniform-policy decoder.

This rule is for a small fixed roster. It neither puts every private
object on every member nor requires all disks in a datacenter to agree on
each write. A smaller control group needs a separately proved way to find
its members and protect all dependent datasets. Do not silently substitute
a subset of the roster. Preserve supported uniform workloads through the
same catalog binding and verify their control placement before cutover.

| Stage | What the implementation must carry forward |
| --- | --- |
| Discover | Use one wire definition for the two decoders and the [VFS size check](../../crates/tidefs-kmod-posix-vfs/src/mount.rs). Keep scan, [import](../../crates/tidefs-pool-import/src/lib.rs) and [kernel projection](../../crates/tidefs-kernel-storage-io/src/pool_superblock.rs) in agreement. Preserve the bootstrap rule, required features, topology and lifecycle evidence through export, relabel and replacement. No default when evidence is missing. |
| Select | Check the exact ordered roster and each member's own identity. Apply the existing lifecycle and selector rules, including the missing-member decision below. The bootstrap rule identifies where to look, not which candidate won. |
| Open | Authenticate the selected catalog and each requested policy binding. Only then derive data placement, read eligibility and repair obligations. A scan without this evidence reports topology, not a dataset's protection. |

Use fresh media for the cutover. Check **every** primary and backup label
before publishing a usable Pool. Reject a recognizable conflicting family;
do not treat it as a damaged redundant copy and repair it away. An old
reader could skip an unfamiliar primary and follow an intact old backup.
Never leave such a backup on a released image. Do not infer safety from
one decoder rejecting a tag or from a checksum failure.

For acceptance, preserve the pre-change installed CLI and kernel on a
separate guest. Give each a copy of the complete new images with correct
checksums. Require refusal without a mount, block endpoint or member
mutation. On the new build also try an absent extension, a nonzero
reserved byte, a missing required feature, a conflicting backup and a
reordered roster. Reseal each test image so the intended check runs.
Finally, with the same roster and bootstrap rule, exchange the file and
volume protection requests. After export and cold import the verified
private receipt widths must exchange too. The common placement must not.

## Make the first mixed Pool recoverable

Use the existing label, receipt and selector authorities. This example
chooses a conservative control placement derived from the dependencies:

- The [labels and roster](../POOL_IMPORT_EXPORT_DEVICE_TOPOLOGY_DESIGN.md#current-source-boundary)
  establish Pool ID, the three member identities and incarnations, topology
  epoch, and the location and verification rule for the common decision.
  They must suffice without first opening the root filesystem. A label does
  not supply data policy or elect a newer root.
- Put the common root, catalog, required policy definitions, allocation and
  replay facts needed for import, and their strict decision evidence on all
  three members for this case. Keep the existing required receipt copies.
  Verify and seal the entire required prepare before any selector can pick
  the successor. Finish and verify selection on all three before durable
  acknowledgement. Do not open the next decision until the previous one
  has converged. The cost belongs to common publication, not to the file's
  payload width. Charge it in the [same physical plan](pool-writeback-and-reuse.md#keep-every-accepted-write-payable).
- Protect each typed root, private map, payload and replay path for its own
  binding. A two-copy object needs two complete independent copies; they
  need not use the same pair as the next object. A one-copy payload stays
  one copy. A shared node belongs to the union of its dependents' obligations.
  Put cross-dataset ordering and replay boundaries in the protected common
  state. Don't require traversal of an unavailable private tree to discover
  the other dataset's root or reconstruct its acknowledged prefix.
- Admit only operations whose complete graph has this coverage. Reject
  volume creation without modifying the filesystem if an additional common
  dependency cannot be protected. Restrict changes to the control roster
  until the [topology protocol](../POOL_IMPORT_EXPORT_DEVICE_TOPOLOGY_DESIGN.md)
  proves the old and new decisions cannot conflict. In particular, a stale
  label on a returning member is not a vote.

Three control placements are a cost to measure on this fixed roster, not a
rule to copy every root to every disk in a datacenter. Preserve the local
singleton with no network. A larger control group needs a proved decision
and discovery rule for its loss sets before it can replace this bound.
Measure common bytes, barriers, the slowest required member and cold-open
work separately from payload replication. Batch compatible edits under the
same decision; never drop required evidence to win a comparison.

### When can sync finish at one site?

**Design for [partitioned publication](adaptive-storage.md#scale-the-authority-as-well-as-the-data-path),
not a mode of the three-member protocol.** A file at site A shares a Pool
with a volume that must commit at A and B. Isolate B before a new file sync.
Can A finish without a new message from outside A? The answer depends on
what the sync must publish, not on the carrier or a nearby copy of the file.

At `dd24843a2`, [`PoolRuntime`](../../crates/tidefs-pool-runtime/src/lib.rs)
replaces one typed root in `next_dataset_root`, but advances the common
generation. `publish_funded_root` encodes member frontiers with that root.
If the **decision for this root** requires B, the file must wait or fail.
Splitting the locks, caching B's old vote or moving the volume to a separate
queue cannot change that. Conversely, a remote volume alone does not make
its voter a participant in every local write.

| File operation at A | What the owner must establish |
| --- | --- |
| Overwrite with a separate local decision | The selected directory grants the file group its own selector, log, receipt numbers and funded ranges. A can still fence conflicting owners. All required writes, barriers and the group's decision can finish at A. The volume's unresolved flush remains pending. |
| Same overwrite, but the next allocation needs a shared grant refill | The local data path is insufficient. Obtain the refill under its actual authority or stop before accepting work that needs it. Never spend the volume's unused reservation. |
| Retain an immutable object already protected at B | Reuse an existing verified reference only if a durable pin covers this use and prevents retirement through a partition and rejoin. A new pin, stronger promise or fresh remote check needs its own decision. |
| Change a shared catalog entry, move a group or take a Pool-wide cut | Include every affected frontier. Keep the operation together or refuse it. A local file sync cannot complete a Pool export. |

For the first row, the directory selects a **group and epoch**, not a
changing pointer to each new file root. Recovery follows the selected
group's own decision. If A is lost, a surviving volume must not need A's
latest private root to establish its own prefix. Mark the file unavailable
when its promise does not cover that loss. Never reopen an earlier file
root as current. If a replacement owner can start elsewhere without first
fencing A, the local decision was unsafe. Require the proposed
[handoff checks](adaptive-storage.md#hand-off-a-physical-grant) or keep one
decision group. Losing a required voter is not a reason to change groups.

#### Find the outstanding dependencies

Use the same check for `fsync` and volume FLUSH. Pin one directory epoch,
operation prefix and jointly funded plan. Start from the requested reply
and collect its prerequisites, including earlier ordered operations. Name
each fact by its exact object, version and authority. Treat an already
confirmed fact as available only while its evidence remains valid. A lost
reply or a transport completion is not proof of persistence.

For each step that can run at A, list the facts it requires and the one
it can establish. Exclude steps that require new remote work. Track
possible results separately from actual confirmations. For example, if a
common selector waits for the file sync that itself needs that selector,
neither becomes possible merely by putting both on a queue.

- For a short ordered chain, check prerequisites inline. For a shared graph,
  count missing inputs per step. Index waiting steps by input. Queue known
  facts and results of steps with no inputs. Process each distinct fact
  once, releasing a result when its last input arrives. With dense indices,
  time and space are linear in reached facts, steps and input edges, not in
  idle groups or sites. Do not mix alternatives that spend the same credit
  or rely on different terms.
- Stop on a proven order for the reply. A negative answer requires exhausting
  the alternatives for this plan: no enabled step can add a missing fact.
  A work cap, omitted edge or stale epoch means **unknown**. Fall back to
  the complete ordered path. Even a negative answer says nothing about
  other plans or permanent space exhaustion.
- Execute the selected steps, confirm each actual result and recheck the
  grants before publication. Invalidate the plan on an authority change.
  Resolve an uncertain decision under its original identity before retry.

[`LocalSync.closed_trace_exact`](../../proofs/local-root/RecoveryRoutes.v)
checks that a closed result reached by valid steps contains exactly the facts
obtainable in any order, including repeated attempts. It assumes complete
local rules and stable facts. It proves neither membership safety nor I/O
success. For three facts, three ordered rules (any input subset and one
output each) and every initial set, a separate queue simulation matched
exhaustive state search in 110,592 cases. A single forward pass missed
reachable facts in 1,812. These counts do not measure network latency.

### Which roots were current together?

At `0091689c7`, [`snapshot create pool@name`](../../apps/tidefsctl/src/commands/snapshot.rs)
targets the root filesystem, not every dataset. Keep that scope. A real
Pool-wide operation is [export](../../apps/tidefsctl/src/commands/pool.rs).
The [live owner](../../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs)
checks block attachments while closing admission and waits for shutdown.
Preserve both checks if [publication splits](adaptive-storage.md#scale-the-authority-as-well-as-the-data-path).

**Export needs a final decision.** Use the ordered Pool directory to bind
one operation ID to the complete roster, bindings and authority epochs.
Exclude concurrent reconfiguration. First bar new attachments across the
roster and check existing ones. On a live FUSE Pool, refuse export before
any unmount if a named volume is attached. Release the admission holds
on a confirmed refusal. A status scan alone races a new attachment.

Close new work, finish accepted writes and barriers, and fence late effects
on every group. Reserve drain capacity before closing. Each group records
its sealed final root and keeps the seal across takeover. The directory
selects one export record covering every seal. No group can reopen on a
timeout. After a lost reply, recover that decision under the same ID and
finish shutdown before reporting success. An incomplete drain is not an
export. Keep failed or uncertain groups closed until recovery can finish
the operation or establish an explicit safe return to service. Import must
check the selected roots and start new fenced epochs, not resume old grants.

**A retained view of committed roots needs less.** If the caller only
needs roots that coexisted during the operation, try one observation in
two rounds. This is not a new snapshot command. It cannot cover dirty
state, promise the latest roots at publication, or commit a change across
groups. For example, read the old file root twice, sync the file, then
write and flush a dependent volume record. Read the new volume root twice.
Both pairs match, yet the old file and new record never existed together.

1. Bind the request and its exact scope in the directory. In parallel ask
   each current authority to pin its committed root and dependencies against
   retirement. Bind the pin to the operation, group incarnation, authority
   epoch, non-reused publication number and root digest. A rollback to
   identical bytes still advances the number. Refuse wraparound.
2. Wait for **all** first replies before issuing any second read. Read each
   group's current decision again, not its pin. Require fresh authoritative
   replies for this round, with matching identities and an unchanged
   directory binding. The gap between rounds is a common point in the
   event order. No synchronized clocks or per-write global counter are needed.
3. Select the complete pinned vector once in the directory under the same
   binding or record an abort. Do not mix replies from different attempts.
   Expose only a selected view, explicitly as of that cut. A changed root,
   missing group, stale reply or invalid epoch cannot qualify. Keep prepared
   pins durable across owner loss. Reconcile uncertain outcomes before
   releasing them. Fence late prepares after abort. Retire selected pins
   only after the view and all its readers have released them.

For `G` groups, use one slot per directory entry and count each reply once
per round. Both rounds together take `O(G)` work and storage plus the pins
and directory decision. The slowest required site limits each round. Under
churn, skip the optimistic attempt or fall back once to a funded pause of
new admissions across the scope. Let admitted work publish, then hold
each drained group at its frontier until all pins are secure or refuse.
Never loop until writers go quiet. Use the existing owner for one group.
Do not split if the Pool cannot fund its required global operations.

[`PoolCut.overlap_exact`](../../proofs/local-root/RecoveryRoutes.v) checks
the precise limit of matching endpoint observations. For a fixed roster
and nondecreasing versions, they guarantee a common view for every possible
history exactly when the observation intervals share a point. Without
overlap the roots *might* have coexisted, but the observations cannot prove
it. `not_a_seal` shows why that point alone cannot authorize export. The
model assumes ordered, truthful reads. It does not prove pin durability,
membership, fencing or shutdown. An independent enumeration interleaved two
ordered reads and one publication per group for three groups. Of 45,360
orders, 13,440 had matching pairs. In 888 of those the roots never coexisted.
None of the 3,240 matching cases with overlap had that failure.

## What two survivors can prove

Keep the [existing first-selection boundary](pool-writeback-and-reuse.md#separate-the-canonical-receipts-identity-from-its-selection).
Only the canonical selector can activate a prepared receipt. A receipt
append, a generation ceiling, two equal digests or successful reconstruction
cannot do so. The following **additional evidence is required** to reason
about a missing selector. Existing complete-roster checks do not prove it.

First establish exclusive custody for inspection, the exact unchanged roster,
one authenticated predecessor and at most one possible direct successor.
Check that every prepare links to the same parent and successor. Account
for a possible **next** transition even when both visible selectors agree:
that apparent winner could itself be the parent of an interrupted choice.
If they show the same selected root, use it as the parent and check pending
evidence for its successor. If they differ, verify a direct edge, the lagging
member's exact prepare and the rule excluding a further activation.
If the observations cannot be reduced to this single boundary, refuse.
Don't apply this argument across removal, replacement, reconfiguration,
unknown device writes or loss of cluster authority.

For this boundary normalize each surviving member to one of three facts:

- **Closed:** the predecessor is selected and this member positively rules
  out a completed prepare for this transition.
- **Armed:** the predecessor is selected and the member has durably bound
  the exact pending prepare to it. This cannot elect a successor.
- **Chosen:** this member's selector activated that exact successor.

Require every member armed before the first possible activation. An armed
member must stay armed or advance to chosen while a selection could exist.
One proposed encoding extends the existing member control record to bind
its selected identity and the pending direct prepare, if any. Seal the
pending evidence with preparation; clear it only through verified selection
or a proved full-roster abort with no selection and all I/O terminal. Cover
both selector copies and the witness under the same ordering. A torn update
must not make an armed member look closed. If the surviving record cannot
establish that, return unknown and refuse. Absence from a scan is not a
closed record. Prove the write order, including torn sectors, abort and
reuse, before relying on these facts. Do not add a competing selector.

| Surviving facts, either order | Pool decision for inspection |
| --- | --- |
| Closed + Closed or Closed + Armed | Predecessor. The missing member could not have activated alone. |
| Armed + Armed | Unresolved. The missing member may be armed or chosen. |
| Chosen + Armed or Chosen + Chosen | Successor only. Still verify the selected dependencies. |
| Closed + Chosen, contradictory links, or unverified state | Refuse. A required invariant or its evidence is missing. |

**Why agreement is insufficient.** Cut immediately before the first selector
activation. Then repeat immediately after activation on disk A. Hide A on
both boots. B and C have identical armed states, but the first history
selects the predecessor and the second the successor. Picking either root
unconditionally gives the wrong answer in one history. No read-only retry
on B and C can supply the missing fact.

[MissingSelector.v](../../proofs/local-root/MissingSelector.v) checks the
table against all hidden states, proves the indistinguishability result,
and checks the read rule below. It assumes verified facts for this one
transition, not a particular sector layout, a safe abort implementation,
or the ability to infer a unique parent from arbitrary media.

### Keep pending evidence specific to one attempt

A retry may prepare the same successor from the same parent. Matching the
edge is not enough: both control copies must bind the same fresh attempt
identity to that edge and roster. Do not reuse the identity after a cut or
an abort. A durable sequence that survives clearing the pending field is
one way to provide freshness; the encoding and its recovery are still open.

For inspection, establish Chosen under the existing selector and recovery
rules. Pending evidence neither replaces the selector nor changes when
its third sector can be used. Where the selector verifies the predecessor,
classify two authenticated clear records as
Closed, or two exact pending records for this attempt as Armed. Treat a
torn copy, a mixed pair, or an older attempt as unknown. Do not let a
missing pending record count as a clear one. Both copies on every member
must be durable before any activation. To abort and clear them, first end
all outstanding I/O, then verify no selection on all three original members
under exclusive custody. An unreadable or missing selector does not prove
that activation did not happen.

`PrepareEvidence` in [MissingSelector.v](../../proofs/local-root/MissingSelector.v)
checks the exact-match and abort rules. After the first activation, loss of
a copy on either visible armed member yields unknown, not evidence for the
predecessor. That deliberately trades some inspection availability for a
simple rule. The model assumes a torn write yields an unchanged or
unreadable copy, not an older authenticated sector, and relies on the
ordinary selector to verify Chosen. It does not choose a sector layout or
prove how to maintain attempt freshness after a crash.

Put pending evidence in the existing prepare turn if its ordering permits.
A separate barrier on every sync would add a round trip to the slowest
member. Measure the complete sync and recovery, not just the evidence read.

Test this on the real publisher before using it: cut between the two
pending writes and between the two clear writes, then retry the same edge.
Keep one or both pending copies from the first attempt and vary which
member is absent. After all three members have prepared the retry, cut
before and after its first selection. With the selecting member hidden,
require the same refusal for a changed view. Restore the complete roster
and require the two different exact outcomes. Do not add a separate log
or a new selection path to make the inspection pass.

## Open only the proven view

For each possible decision independently, verify the requested name and ID,
access conditions, policy revision, typed root, replay frontier, key scope,
geometry and every dependency needed by the operation. Bind lazy reads to
that immutable view. Compare exact authenticated commitments to avoid a full
walk at open. Missing or invalid evidence is not an alternative answer.

- **One forced decision:** serve only from it. Never fall back to an older
  readable root when the selected one is damaged. Isolate an unavailable
  weaker dataset only after proving its missing state private. Preserve its
  claims, pins and physical ranges. Refuse Pool-wide actions requiring it.
- **Two possible decisions:** do not report an imported writable Pool, a
  selected generation, or a successful Pool-wide check. A named read-only
  view is safe only if the *entire observable result* is verified and
  identical under both, including authorization and all future reads through
  that handle. Pin both interpretations. A shared payload hash alone cannot
  establish this. If the carrier exposes other state it cannot reconcile,
  refuse the open. Start by refusing unresolved imports until such isolation
  is implemented. No repair, log application to media, release or export
  marker may follow an ambiguous decision.
- **A missing target:** replace the Pool-policy equality in
  `read_only_missing_member_budget` with evidence for this exact reference.
  Match the absent incarnation against the admitted loss, then verify every
  required present receipt and the surviving body against the expected
  role, length and digest. A corrupt present copy is not an absent device.
  A successful degraded read is not proof of full protection. Report the
  missing copy separately. If all private copies are gone, report unavailable,
  not a hole, deleted dataset or empty namespace.

With only the unordered evidence above, obtain the missing authenticated
decision and apply the complete-roster rules under exclusive custody. If the
member is permanently gone, those facts cannot always recover a changed
view. Do not promise availability for that combined failure.

## Finish a pending decision without guessing

A recovery writer can do something a read-only inspector cannot: **complete
the exact operation**. That is safe only if the operation was authorized to
finish and all its required prepares are known durable. The two armed disks
in the example above cannot prove the latter by themselves. C could also
have stopped before preparing. Do not solve this by treating a prepare as a
selection or by reissuing the original user request.

### Order the same three members

For this fixed-roster design, bind roles A, B and C to the ordered member
incarnations in the authenticated predecessor, before starting the change.
Every reader must derive the same roles, even when a member is absent. Never
assign roles by discovery order, current speed, mount or choice of recovery
owner. Require these durable dependencies for **one** pending successor:

1. Prepare A and B in parallel. Verify both, including exact parents,
   receipt births, sealed tails and all dependencies they owe. Finish the
   full placement and permission checks before the final arm can take effect.
2. Arm C **last**. Stage its data earlier if useful, but a recoverable arm on
   C must certify completion of both peers' prepares and its own. If C can
   become armed before its required data is durable, the ordering is broken.
3. Activate A and B. At least one of them must be durably chosen and
   verified before issuing anything that can activate C. This includes a
   witness that the reader could use after torn ordinary selector writes.
   Verify all three choices before acknowledging success to the writer.
4. A full owner may abort only after draining all effects and proving **no**
   choice on any member. Disarm C durably first, then A and B. Keep the
   original candidate and predecessor until all old writes are terminal and
   reuse cannot resurrect an abandoned arm. Never start a different candidate
   on the strength of a two-member observation.

This adds two implications to the [inspection rule](#what-two-survivors-can-prove):
C ready implies both early members ready, and C chosen implies at least one
early member chosen. Ready here means armed or already chosen. Reject a
visible violation, including a closed peer beside an armed C. A damaged
member with unknown state is not a closed member.

| Missing | Two matching prepares, neither visible selector activated | Why |
| --- | --- | --- |
| C | The predecessor still wins. No recovery write is needed to inspect it. Keep the unresolved operation fenced. | Both possible first selectors are present and neither selected. This is not a completed abort. |
| A or B | Read-only inspection still cannot decide a changed view. An authorized recovery may activate the **surviving early peer**, then C. | C proves that both early peers prepared. The hidden one is armed or chosen. Activating the visible peer is valid in either case. |

For example, hide A. B and C both show the same armed successor. If A
already chose it, activating B continues that choice. If A was only armed,
activating B makes the first choice **now**. Record completion, not a claim
that the old caller received success. C alone may never select first. The
ordinary selectors remain the only decision. No extra election log is needed
for this argument.

### Restrict the recovery writer

- Require an explicit recovery operation with exclusive custody, a fenced
  previous owner, drained device work and a stable missing-member boundary.
  Refuse if another host could activate, abort or reuse any member. A timeout,
  an unreachable route or seeing two labels is not exclusion.
- Revalidate the exact identity, durable authorization to finish, protected
  dependencies, reserved completion space and the admitted loss. Include
  every side effect of the batch. A prepared topology change, irreversible
  external effect, unresolved replay, or a required missing private body
  that prevents verification disqualifies this completion. Never publish
  just the convenient half of a group. Keep unrelated unavailable state
  isolated as required by the [view rule](#open-only-the-proven-view).
- Permit only the specified selector writes for the exact prepared successor.
  No new allocation, changed layout, invented replacement, grant, user write
  or retirement. Verify the surviving early choice before C. If interrupted,
  re-read under custody: two arms restart at the early peer; that peer chosen
  and C armed resumes at C; both chosen need no repeat. A lost reply is not
  evidence of failure. Unknown selector effects stop the operation.
- With both survivors chosen, any later pair of these exact member images
  contains a choice. On return, check the missing member's incarnation,
  parent and exact candidate before completing a lagging selector. Never let
  a reappearing disk roll back a selection. Quarantine contradictions. Allow
  new writes only after complete-roster convergence, ordinary health checks
  and restoration of protection. A permanently absent member still needs a
  separately proved replacement protocol.

[OrderedPreparation.v](../../proofs/local-root/OrderedPreparation.v) checks
all three missing positions, every compatible hidden state, and arbitrary
prefixes of the ordered steps, including aborts. It proves that the ambiguous
case permits the early activation in every compatible history, that a retry
can finish C, and that a returning member with the same verified history can
converge. It assumes each step resolves to its exact old or new fact. It does
not prove the sector encoding, write exclusion, repeated candidate reuse,
payload preservation or permission to finish a real command.

**Cost and decision.** This candidate introduces four ordered durability
stages (prepare A/B, arm C, select on an early member, select C) instead of
just parallel prepare and parallel selection. These are dependencies, not
measured flush counts. Charge every additional wait to the affected sync.
Measure cold recovery and normal throughput and p95 at equal protection,
including a slow C. Compare with requiring the missing member back. If the
extra ordering does not pay, retain safe refusal and the narrower advertised
failure contract. Never apply the ordered inference to unordered evidence.
The current three-member proof says nothing about a two-disk mirror or
cross-site consensus. Do not enable mixed creation until the installed
[operator journeys](../PRODUCT_BACKLOG.md#reuse-the-operator-journeys) cover
the actual contract.
