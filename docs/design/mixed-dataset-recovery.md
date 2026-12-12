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
activation. Then repeat immediately after activation on disk C. Hide C on
both boots. A and B have identical armed states, but the first history
selects the predecessor and the second the successor. Picking either root
unconditionally gives the wrong answer in one history. No read-only retry
on A and B can supply the missing fact.

[MissingSelector.v](../../proofs/local-root/MissingSelector.v) checks the
table against all hidden states, proves the indistinguishability result,
and checks the read rule below. It assumes verified facts for this one
transition, not a particular sector layout, a safe abort implementation,
or the ability to infer a unique parent from arbitrary media.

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

Recover an ambiguous choice by obtaining the missing authenticated decision
and applying the complete-roster rules under exclusive custody. If the
member is permanently gone, the three facts alone cannot always recover a
changed view. **Do not promise availability for that combined failure.** A
policy requiring it needs a different proved decision protocol. Do not allow
mixed creation until its actual failure contract passes on the installed
[operator journeys](../PRODUCT_BACKLOG.md#reuse-the-operator-journeys).
