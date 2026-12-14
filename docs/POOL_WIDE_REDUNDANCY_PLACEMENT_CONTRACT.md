# Dataset policy and Pool-wide placement

**Design target for the [four modes](ARCHITECTURE.md#four-mode-product-architecture).**
A dataset is a filesystem or volume in the existing catalog. Its placement
policy travels with its stable identity. A node offers devices. The Pool
allocates across the eligible devices. Neither a device group, a node, a
mount, nor a block driver chooses how many copies a dataset gets.

For example, on the same three disks, a build tree can request one copy
and a volume two. A second filesystem can request two too. Any eligible
pair can hold a mirrored allocation. Attaching the volume through a live
FUSE owner, a standalone owner, or a different block transport changes
neither its policy nor its receipts. Adding a fourth disk changes future
choices, not the meaning of any committed byte. This example is an
acceptance test to build, **not an available configuration**.

## Where the implementation differs

Source baseline: `tidefs/tidefs@1b0d1475a`. Follow the decision across the
callers. Moving just the CLI option would leave conflicting authorities.

| Decision | Existing code | Required change |
| --- | --- | --- |
| Choose protection | [Pool create](../apps/tidefsctl/src/commands/pool.rs) and [cluster](../apps/tidefsctl/src/commands/cluster.rs) parse similar layouts. The [catalog](../crates/tidefs-dataset-catalog/src/lib.rs) has per-dataset `SyncGuarantee` and properties. | Share layout parsing and validation. Resolve protection in the catalog. A sync requirement cannot stand in for physical layout or vice versa. |
| Price and place | [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs) reads `PoolProperties.redundancy_policy` in `plan_pool_wide_placement_with_credit`, `receipt_from_decision` and preflight checks. [Buffered file admission](../crates/tidefs-local-filesystem/src/write_buffer_space.rs) prices growth from Pool width. | Pass the same resolved requirement through quote, reserve, install and verification. Keep framing, device eligibility and physical credit in Pool. |
| Publish | [Filesystem](../crates/tidefs-local-filesystem/src/lib.rs) checks raw mirror shape. [Volume flush and restore](../crates/tidefs-pool-runtime/src/lib.rs) test Pool geometry to choose a batch. | Both submit dependencies to one publisher. Separate **physical feasibility of a batch** from **protection of each dependency**. Losing a fast path cannot change either promise. |
| Verify and recover | [Volume scrub](../crates/tidefs-pool-runtime/src/volume_scrub.rs) captures one Pool layout. The [receipt](LOCAL_DISTRIBUTED_RECEIPT_AUTHORITY.md) records the actual object policy and targets. | Scrub each object against the selected reference, policy at birth and actual receipt. Do not claim every copy was checked after a logical read. |
| Distribute | A [replicated volume binding](../crates/tidefs-pool-runtime/src/replicated_volume.rs) describes a fixed Raft domain per Pool. | Bind consensus and physical evidence to the same mutation. A committed voter operation is not a count of independent durable data copies. |

Preserve the Pool tests for placement spread (`pool_wide_placement_`),
width, old receipts after device addition, corrupt replay refusal, generation
ordering and evacuation. Extend them with two policies on one roster, then
exercise the same cases through the installed carriers. Those tests describe
the physical layer. They do not establish dataset policy support.

### Share the checkpoint decision before changing the format

Start with one imported local Pool. Hold a successful unsynced file write
while flushing a named volume, then exchange the roles. The first writer
must still be able to sync. Either writer can lose the opportunity to batch
without losing space already promised to it. This is a joint check of the
existing placement path, not a request to commit the two writes together.

At `9c175f0c6` the two paths already meet in [PoolRuntime](../crates/tidefs-pool-runtime/src/lib.rs)
at `try_select_shared_checkpoint`. **Reuse that call.** The gap is what
each caller decides before and after it:

| Caller | Keep with the caller | Move into the shared decision |
| --- | --- | --- |
| [Filesystem persistence](../crates/tidefs-local-filesystem/src/persistence.rs) | Build the root update, transaction metadata and exact reclaim candidate. Bound the scratch copy of the queue. Distinguish unchanged snapshots from a multi-root change. | `try_combined` and `try_publish_combined_filesystem_checkpoint` test singleton eligibility. Preserve the restriction on the current combined operation. A generic mirror capability does not qualify its reclaim handoff. |
| [Volume writeback](../crates/tidefs-pool-runtime/src/lib.rs) | Check the predecessor, pack dirty leaves, encode the new map and volume root. Keep clean sync, quorum apply and dirty local publication distinct. | The `batch` and `mirror_batch` branches test layout, watermark and size before `publish_volume_writeback`. Pass a bounded dependency list to the same decision. Do not equate its byte count with the framed physical cost. |

**One change through both callers.** Keep the current fixed protection
and on-disk records. Pass the operation kind, predecessor, borrowed immutable
dependencies, root size, protected claims and who retires the predecessor.
Runtime owns the claims and authority restrictions. [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
owns roster, generation room, placement, framing, contiguous append space and
the readback bound. A small volume batch can still exceed the shared limit
once the Pool root and receipts are included. Keep cheap rejections ahead of
expensive encoding, but use one definition of each physical limit. Delete
the duplicate shape decisions in these callers when switching them over.

Treat the result at the boundary of **this attempt**:

- **Not eligible, no write started:** retain the predecessor and every
  claim. The caller can use its existing separate preparation only if that
  path independently funds the same operation. A prior receipt refill is
  not undone by declining a later batch.
- **Selected and verified:** install the successor once. Settle only its
  covered claims and answer each waiter at its own durability requirement.
- **Error:** propagate the cause. Never route an error through the decline
  branch. If the result is uncertain, fence and reopen before retrying.

Use the [per-member quote](design/pool-writeback-and-reuse.md#keep-every-accepted-write-payable)
for both paths. In particular, account for the difference between the file
grant floor and workspace in `reserve_volume_edit` and the other pending
payloads passed as `protected_data` at flush. Trace where each obligation
remains covered. Neither adding the same grant twice nor assuming the first
capacity check still holds is safe. This is a source-level question to test,
not an attribution of a recovery failure.

**What would reject the change?** On the same installed build exercise
both sides of the physical bound, including a request whose payload fits
but whose framed batch does not. Confirm which path actually ran. Reject a
missing guard byte, lost grant, retry after a started error, or a successful
sync that cannot be recovered. Compare usable capacity, sync latency and
member work against the previous build with identical protection. A higher
batch rate alone is not a win. Do not expose a per-dataset knob until the
[mixed-policy readers and writers](design/mixed-dataset-recovery.md) agree.

## Bind the promise before admitting work

Use the existing [property registry](../crates/tidefs-dataset-properties/src/lib.rs),
`DatasetCatalog`, and [durability layout](../crates/tidefs-durability-layout/src/lib.rs).
Store one validated placement value, not separately inheritable numbers
that can combine into an unintended layout. Distinguish:

- **Required:** full copies or erasure geometry, eligible storage classes
  and locations, distinct device identities, separation level, and the
  failures the dataset must survive. Mirror copies are complete replicas.
  A k+m layout needs k distinct valid indices to decode. A required site
  boundary cannot be satisfied by two nodes in one site.
- **Acknowledgement:** retain the dataset sync requirement and the exact
  operation's durability floor. Initially require the complete promised
  placement at the durable boundary. Refuse unsupported combinations.
  Buffered acceptance, durable recovery, and ability to continue writing
  after a loss are three different results.
- **Preferences:** read locality, balance, media cost, latency and bandwidth
  can rank legal choices only. Workers, cache space, queue depth, and a
  planner's current performance are not durability properties.

At creation, take an explicit value or **copy** the parent's binding. Set
the [root binding](#place-a-volume-before-the-first-filesystem) at Pool
creation, even with `--no-mount`. Persist the resolved value and its
origin with the dataset, not just an instruction to walk today's parent
paths. Use the same rule for offline and live creation. Changing a parent,
renaming, remounting or moving a writer never silently changes existing
children. A malformed or unresolved policy is an error, not a default.
The ordinary property resolver may discard inherited entries on serialization;
use a materialized value for this field. Remove the independent Pool
data-policy override at cutover.

`PoolRuntime` binds the selected catalog entry, Pool identity, `DatasetId`,
policy revision, predecessor, topology epoch and writer incarnation at
admission. Resolve once per immutable view. Pass references to that view
through grouped operations, not strings or an extra lookup per block. A
revision changes on a policy edit, not on normal writes. Keep it distinct
from a root generation, receipt generation, placement epoch and writer term.
Check the exact inputs again at publication. Reprice stale work before
accepting it. Drain or fence already accepted work under its original
obligations. Never reinterpret it under a cheaper revision.

### Create and inspect the same dataset online and offline

**Proposed interface, not available today.** Use the existing `--property`
on `filesystem create` and `volume create`. Start with one create-only key,
`layout.placement`. For the first [three-member case](design/mixed-dataset-recovery.md#make-the-first-mixed-pool-recoverable),
use `--property layout.placement=single` for a scratch filesystem and
`--property layout.placement=replicated=2` for a volume. The latter requires
two complete copies on distinct physical devices, not two paths to one disk
or tolerance of a node failure. Keep `--sync local` on both. It neither
chooses the copy count nor permits a one-copy durable acknowledgement for
the volume. Do not infer a remote guarantee from two local disks.

| Request | Owner decision |
| --- | --- |
| Explicit value | Parse the layout with the common layout parser. Check supported geometry, scope and feasibility. Refuse an unsupported value even when an ancestor supplies a legal default. |
| Property omitted | For a top-level child copy the reserved root ID's binding. For a nested child require its actual filesystem parent. Store the source ID and revision with the copy. A first root filesystem uses the previously selected root binding. |
| Empty, `-`, duplicate, conflicting or unknown value | Reject before reserving space. Neither a property clear nor an unrecognized request means omission. Do not allow generic `set` or inheritance reset to bypass the protected transition. |
| Parent removed, recreated or changed during admission | Check the parent ID, revision and target vacancy again at selection. Refuse a stale request rather than creating under the replacement's policy. |

The [CLI parser](../apps/tidefsctl/src/parser.rs) splits at the first `=`.
Keep the rest as one value. Pass explicit versus omitted intent through
[offline create](../apps/tidefsctl/src/commands/dataset.rs) and
[live create](../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs).
Validate at the accepting owner even for a request that bypasses the CLI.
Resolve in the common catalog transaction before either engine constructs
the first root. Keep the canonical-member route's property refusal until it
can honor that same transaction. An unavailable live owner is not permission
to open a second writer. If the reply is lost, [identify the create](#which-create-won)
before attributing the selected dataset to the caller.

Serve `get layout.placement`, `get all` and `list-props` through the same
[property rows](../crates/tidefs-local-filesystem/src/operator_properties.rs)
for both kinds. Return the active value read-only, with dataset ID, policy
revision and explicit, root-default or copied origin. Keep the source of the
observation (live owner or offline root) distinct from that origin. Do not
run ordinary inheritance again or emit a registry default for missing data.
Return the same meaning in text and JSON. Keep `sync.guarantee` separate.

Reading this property must not require a scrub. Report requested changes
and observed health separately, with the view and verification scope. A
missing disk can leave `replicated=2` active but degraded. Without current
coverage evidence report unknown, not healthy. A successful read from one
replica says nothing about the other. If the binding itself cannot be
authenticated, fail the query rather than reporting an inferred policy.

#### Place a volume before the first filesystem

**A top-level volume needs no root filesystem.** On `9c9f76917` the
[Linux volume-first test](../validation/local-volume-snapshot-identity/README.md#use-a-volume-and-clone-before-the-first-filesystem)
synced a volume, took a snapshot and wrote a clone without a filesystem
key. The catalog contained exactly those three objects. `tank/copy`
worked. `tank/root/copy` needed a filesystem at `root`. Both names
worked after root creation and exposed different bytes on reopen.
Requiring a mounted filesystem for placement would break standalone ublk.

At that revision [offline create](../apps/tidefsctl/src/commands/dataset.rs) and
[clone preparation](../crates/tidefs-pool-runtime/src/lib.rs) return no
parent ID for a bare name. [Live create](../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs)
checks a filesystem named `root` even for a bare name. Keep the original
path. Resolve two questions in the same catalog operation:

| Destination | Required namespace parent | Source when placement is omitted |
| --- | --- | --- |
| `tank/copy` | None | Reserved root ID, even before its filesystem exists |
| `tank/root/copy` | Active canonical filesystem at `root` | Same reserved ID |
| `tank/projects/copy` | Active filesystem at `projects` | That dataset's ID, never its current ancestor |

Use the same checks for a filesystem, a volume or a clone. An explicit
layout cannot make a missing parent legal. A snapshot belongs to its
source lineage, not this path lookup. Keep separate checks for snapshot
identity, shared data coverage and target vacancy.

**At cutover**, use the [reserved root definition](design/mixed-dataset-recovery.md#reserve-the-root-policy-without-creating-a-filesystem)
in the selected catalog. Treat `pool create --redundancy` as the initial
request for that ID only. Validate it or record the reported default of
one copy on omission. Show the value, revision and deferred status at
creation and on authenticated Pool inspection. Do not list a phantom
filesystem, infer a disk count from the roster or charge a volume write
against the root's current width. Each child has its own binding from birth.

On first writable mount or explicit filesystem creation with no override,
keep that revision. An explicit root layout on first filesystem creation
selects a fresh revision, even for equal bytes. A later policy change
uses the [ordinary transition](#change-policy-without-rewriting-history).
Neither changes existing children. For example, seed two copies, create
`tank/copy`, then explicitly create the root with one copy. A new clone
at `tank/root/copy` gets one copy for private writes. The old clone still
needs two. A shared page must meet both obligations.

Recheck the source ID and revision under the writer before publication.
[RootPlacement.recheck_exact](../proofs/local-root/NamedDatasetIdentity.v)
shows that a successful source lookup still matches exactly when no fresh
revision intervened. Merely activating the same binding preserves a
top-level lookup. Changing away and back invalidates it. The model assumes
verified, non-reverting selections and unbounded revisions. Refuse on
overflow. A match does **not** authorize reuse of a predecessor, quote,
target vacancy or writer fence from before recovery.

#### Reject a placement string without a binding

**Observed below the CLI.** The [installed CLI](../validation/local-dataset-identity/README.md#explicit-placement-before-the-catalog-change)
refused explicit placement before dispatch. A Linux library test on
`81e5c0ad2` passed property bytes directly to
[`create_filesystem_dataset` and `create_volume_dataset`](../crates/tidefs-local-filesystem/src/lib.rs).
Both published all six cases on a 64 MiB singleton and on a pair of
64 MiB members with two-copy replication. The volume size was 1 MiB and
both kinds used local sync. After closing and reopening each Pool, the
test checked all 24 dataset IDs, typed root keys and metadata receipts.
It repeated on fresh media with the same results.

| Input lines for `layout.placement` | Local property after catalog decode | Typed root targets on singleton / mirror |
| --- | --- | --- |
| Omitted | Absent | 1 / 2 |
| `single` | `single` | 1 / 2 |
| `replicated=2` | `replicated=2` | 1 / 2 |
| `replicated=2` then `single` | `single` | 1 / 2 |
| Key without `=` | Absent | 1 / 2 |
| Key followed by `=` | Empty value | 1 / 2 |

The receipt policy followed the Pool in every case. Even the singleton
returned `replicated=2` through `get_properties` with only one target
in the root receipt. This is not a supported operator setting or a test
of payload placement. It shows why exposing the stored string as active
protection would mislead the caller. The [property decoder](../crates/tidefs-dataset-properties/src/lib.rs)
skips malformed lines and replaces earlier values for the same key.
After that conversion the owner cannot distinguish omission from a broken
request or a single value from a conflict.

**The mismatch survives import.** In a [mounted comparison](../validation/local-dataset-identity/README.md#where-mounted-writes-landed-after-owner-creation)
on `67ef41f22`, a file and a volume carrying `replicated=2` each left
their data on only one of two available members of a `single` Pool.
On a two-copy Pool both pages marked `single` appeared on both members.
In [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs),
`plan_pool_wide_placement_with_credit` derives the target count from Pool
properties and `receipt_from_decision` uses the same source for shard roles.
Pass the same resolved binding to both. Changing just the count would
leave the receipt describing a different layout. At cutover check the
selected payload receipts against the dataset binding and the actual
records. A typed root can legitimately have stronger protection than its
private payload.

**Create now checks the supplied fields.** The [filesystem owner](../crates/tidefs-local-filesystem/src/lib.rs)
checks them before staging its initial transaction. The [Pool runtime](../crates/tidefs-pool-runtime/src/lib.rs)
does the same before encoding a volume root or accepting a caller's
typed root. `create_dataset_with_initial_metadata` takes only
`DatasetCreateProperties`, which owns the checked bytes. The scan shares
the property decoder's field boundaries and uses constant extra space.
The [destination parent](#refuse-before-borrowing-a-mutable-catalog) check
reads the selected catalog separately. A checked request is not a policy binding.

Scan once before map insertion, inheritance or reserialization. Keep the
request size and field limits. Split on the first `=` so `replicated=2`
stays intact. Recognize the reserved key wherever the ordinary decoder
would, including after trimming the key. A bare key, empty or invalid
value, or undecodable request must never become omission. Preserve one
of three results, using constant extra space beyond the bounded layout:

| Result | Before cutover | With typed placement |
| --- | --- | --- |
| No placement field | Continue ordinary create | Copy the selected ancestor's binding |
| One valid placement field | Refuse even if it matches the Pool | Check and bind that exact request |
| Broken field or second occurrence, even identical | Refuse | Refuse |

Other valid properties do not reset this result. Carry it across field
batches. Never let a later value clear a refusal. Generic edits must
reject the reserved key, not reserialize it as an ordinary local value.
Keep the distinction between omission and an explicit value in the
[request identity](#which-create-won) even when they resolve to the same
layout. Only one depended on copying the parent's policy.

[`PlacementIntent.scan_exact`](../proofs/local-root/NamedDatasetIdentity.v)
checks that starting from any scanned prefix and processing the remaining
fields gives the same result as keeping every occurrence. The model's
`map_cannot_recover_intent` shows why the final map is insufficient.
`only_omission` proves that before cutover, stopping at the first broken
or explicit field accepts exactly the omissions. These results assume
correct field classification. Test actual bytes, including two
equal values separated by unrelated fields and a bare key followed by a
valid value, on both create paths and direct runtime calls.

Once the [catalog and receipt changes](design/mixed-dataset-recovery.md#bind-the-policy-once-and-verify-it-at-every-use)
land together, carry explicit or omitted intent separately from ordinary
properties. Resolve it once under the selected parent. Never promote
unbound text found on disk into policy. Test every refusal against the
previous generation, name vacancy, pending grants and member bytes. Test
successful creates against the bound revision and actual receipts after
reopen, not against a property round trip.

#### Keep generic property edits out of placement

A create check alone leaves a second write path. On `7d833d48e` the
[direct edit check](../validation/local-dataset-identity/README.md#edit-placement-after-an-ordinary-create)
persisted `replicated=2` on a singleton after an ordinary create. Reading
only registered properties hid the field. Comparing just the typed root
also missed the change. The catalog moved to a new Pool generation while
the dataset root and receipt stayed the same.

Have the owner check the edit before requesting a mutable catalog. For a
generic set or clear, reject the reserved key even when clearing an absent
value. For a [whole property set](../crates/tidefs-dataset-catalog/src/lib.rs),
check both the selected row and the proposed replacement. Omission from a
replacement must not silently erase unbound text on disk. Refuse an edit
to such a row and report the unsupported field. A typed placement change
must use the [policy transition](#change-policy-without-rewriting-history).

**Check the original bytes even for an unrelated assignment.** On
`17cea3238` [changing read-only status](../validation/local-dataset-identity/README.md#change-read-only-status-on-a-row-with-placement-text)
removed a placement line in 16 of 40 CLI edits on rows with that key.
The [offline setter](../apps/tidefsctl/src/commands/dataset.rs) and
[live setter](../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs)
both rebuilt a row from `get_properties`. The [decoder](../crates/tidefs-dataset-properties/src/lib.rs)
skips a bare key and keeps only the last value. Checking the decoded map
or comparing the old and new maps cannot detect the loss.

`DatasetCatalog::prepare_property_edit` now checks the key and selected
row with the [same scan as create](#reject-a-placement-string-without-a-binding)
before decoding. It checks the serialized result too: a string value can
introduce a new line. Offline preflight repeats after writable recovery,
including the ID check. `PoolRuntime::replace_dataset_properties` checks
both rows even for direct replacements. Refusal needs only path lookups
and work on the target properties. Success still copies the catalog once.

**Whole-catalog staging is a different boundary.** A lifecycle transaction
can replace any row. Before consuming it, the [Pool owner](../crates/tidefs-pool-runtime/src/lib.rs)
compares the actual rows by stable ID across renames. A new row must be
clean. A surviving row must have identical property bytes or pass the
scan on both sides. Unchanged siblings need no interpretation. For `n`
rows this costs `O(n log n)` plus bytes compared or scanned, with `O(n)`
temporary IDs and borrowed slices. No such join runs on a flush without
a staged catalog. Retain the full check until the
[changed ranges are proved complete](design/bounded-metadata-publication.md#check-the-catalog-without-joining-it-all-again).
[Edit.admit_exact and Edit.unchanged_or_clean](../proofs/local-root/DatasetPropertyRoot.v)
check these two decisions given a correct scan, equality and ID match.
They do not prove the Rust implementation or durability.
Keep candidate reads private to the transaction. An operator query must
see the selected row. On clean refusal remove only this edit's staged
state. An unrelated sync must not publish the rejected edit or lose its
own grant. If selection is uncertain, fence the owner and reopen.

#### Refuse before borrowing a mutable catalog

An unchanged catalog can still block a write. In the [Linux check](../validation/local-dataset-identity/README.md#flush-before-any-other-publication),
`set_properties` returned `NotFound` without changing a byte. A subsequent
dirty volume flush failed twice. `PoolRuntime::dataset_catalog_mut` installs
a pending copy **before** the setter runs. `check_dirty_flush_capacity`
rejects any such copy. Putting a placement check only inside the setter
would leave the same problem on a new error path.

Use one read-only preparation step in the catalog under the Pool owner's
borrow. Feed the original fields to the [placement scan](#reject-a-placement-string-without-a-binding)
for each input below. Before cutover every input must report omission.
Check only rows the decision uses. Never treat a failed lookup as omission.

| Operation | Selected bytes to check | Caller input to check |
| --- | --- | --- |
| Create filesystem or volume | Destination parent | Original create fields |
| Edit | Target row, before decoding | Requested keys including clears, and the proposed serialized row |
| Clone volume | Destination parent, not the snapshot as a policy source | No local override. Keep the independent snapshot and lineage checks. |

[`DatasetCatalog::check_creation_parent`](../crates/tidefs-dataset-catalog/src/lib.rs)
derives the parent from the full destination path. A bare child checks
`root` when present but has no namespace parent ID. Only a verified catalog
without `root` or a verified fresh Pool permits a bare child without this
lookup succeeding. A nested child always needs its own parent. Each row
checked must be an active filesystem with no placement field. The owner
also checks new filesystems and volumes in staged catalogs against both
the selected and proposed parents. Snapshots keep their source lineage.

[`DestinationParent.recheck`](../proofs/local-root/NamedDatasetIdentity.v)
proves that checking twice and comparing the successful results requires
two eligible selections and, for nested names, the same parent ID. It
assumes correct lookup and field classification. At cutover require the
[root binding](#place-a-volume-before-the-first-filesystem) even in an
empty Pool. Reuse the checked decision only within that borrow.
An offline reopen or a released borrow requires another check, including
the identities on which admission depended. Do not copy the catalog to
reject a request. The scan costs one pass over the bounded input bytes,
apart from catalog lookups. Do not put it on each file or volume write.

The live and offline setters now publish a private successor through one
owner operation. If another transaction already owns a candidate, the
edit declines without touching it. Do not clear the shared slot on every error
or let volume flush silently publish pending edits. A caller using the
low-level staging API still owns its transaction until it publishes or
discards it. No such responsibility may escape a completed admin call.

Test a clean refusal with **dirty volume flush first**, before a file
checkpoint, another successful edit or any caller cleanup. With all other
flush conditions satisfied, [Pending.probe_exact](../proofs/local-root/DatasetPropertyRoot.v)
proves that, among committed catalog inspections, consuming file checkpoints
and dirty flushes, a trace distinguishes every pending candidate from none
exactly when it flushes before any consuming checkpoint. A byte-identical
copy defeats every other order. This does not assume every file sync
consumes a candidate or prove that a blocked flush has only one cause.

#### Bind a clone to the destination parent's placement decision

The destination parent can keep its ID and typed root while its placement
text changes. On `905054798` the [Linux clone check](../validation/local-dataset-identity/README.md#clone-admission-under-a-parent-with-placement-text)
added unsupported text to two parents. Both live and offline clone creation
succeeded. With `replicated=2` on the parent and `single` on the Pool,
the new ublk page appeared on only one member image.

[PoolRuntime::prepare_volume_clone](../crates/tidefs-pool-runtime/src/lib.rs)
now checks the [original destination parent row](#refuse-before-borrowing-a-mutable-catalog)
before reading the snapshot map. Any reserved field stops the clone, even
one that agrees with the Pool. Offline creation checks at read-only admission
and again after writable recovery. The live owner checks in its single
catalog transaction.

At cutover, retain the [placement source](#place-a-volume-before-the-first-filesystem)
ID and revision alongside the namespace parent check and exact snapshot
reference in `VolumeCloneAdmission`. Recheck all of them at publication.
Refuse a changed revision even if the width stayed the same. An unrelated
sibling edit need not invalidate this decision. Copy the resolved value
and origin into the new clone's binding alongside its
ID and lineage. Check [shared bytes](#keep-shared-bytes-protected-after-promotion-or-rollback)
against that binding before selection. Never follow a later parent edit.

[`DestinationPlacement.publication_exact`](../proofs/mount-admission/OfflineVolumeClone.v)
checks that the proposed gate preserves the existing identity checks and
requires two successful resolutions of the same decision. Two failures
must not compare equal. The proof assumes authenticated resolution. It
does not check the Rust decoder or whether the shared map qualifies.

#### Which create won?

A dataset ID identifies a selected dataset, not an attempt. At `d032e539e`
both create routes use [PoolRuntime::next_named_dataset_id](../crates/tidefs-pool-runtime/src/lib.rs).
The ID combines a Pool prefix and the next generation. Consider two
requests for `tank/v` with the same geometry and two-copy policy:

1. A wins at generation 19 and loses the reply.
2. A stops before selection. Recovery finds generation 18. B wins at 19.

Even the ID, original request arguments and resolved policy can agree
in both histories. The first caller must not take ownership of B's volume.
Changing how the CLI compares those fields cannot tell the histories apart.

**Cutover rule.** Before dispatch the caller keeps a fresh invocation
value and the original arguments. Carry them through the existing
[live request](../crates/tidefs-vfs-engine/src/lib.rs) or offline call.
In the common create transaction, bind a fixed-size creation stamp to
the full Pool GUID, invocation and canonical request. Include path, kind,
geometry, sync and properties, distinguishing omission from an explicit
value. Exclude output format, member path aliases and transport. The owner
checks the request and resolves the parent and policy as above. Select
the stamp with the dataset ID, original policy and source revision and
the first typed root. A prepared object or matching receipt is insufficient.

After a lost reply, perform a **read-only** check through the authorized
owner or recovered root. Match the stamp on a verified catalog entry
joined to its typed root. Report creation separately from the current
name, active policy and any later mount or attach result. Keep the stamp
through rename and policy change. A new clone or recreation must not copy
it. A different stamp, a missing entry after deletion, or loss of the
caller's invocation leaves the original outcome unknown. Never turn that
answer into a second create. A stamp confers no authority to open, alter
or delete a dataset. Fail on inconsistent authenticated evidence.

Start with exact path lookup. [DatasetCatalog::get_by_id](../crates/tidefs-dataset-catalog/src/lib.rs)
walks the entries at this revision. Use a known ID to find a renamed
entry only with a bounded index tied to the selected root. Otherwise
report unknown rather than scanning the catalog. Keep one stamp per
retained birth, not a history of attempts. With a 32-byte stamp a million
births add 32 MB before framing and replication. Count that cost in the
catalog and pending root prices.

[NamedDatasetIdentity.v](../proofs/local-root/NamedDatasetIdentity.v)
checks the ambiguity and the positive match (`LostReply`). It assumes
distinct stamps for distinct attempts and a verified selected binding.
It does not prove uniqueness of issued values, digest security, retention
or wire support. Test both histories through the [installed identity
fixture](../validation/local-dataset-identity/README.md), exchanging live
and offline routes. Include an omitted policy and an explicit equal one,
rename and recreation. Compare catalog growth and cold lookup cost. Reject
any false success or reconciliation that mutates either member.

#### Separate Pool membership from verified protection

**Both devices can be online while one copy is unreadable.** On the
[damaged mirror](../validation/mounted-repair-workers/README.md#pool-status-with-one-damaged-copy),
the installed CLI still reported `Online` after scrub failed. At `c7fbe3dd4`
the [offline command](../apps/tidefsctl/src/commands/pool.rs) shows health
from assembled labels. The [mounted owner](../apps/tidefs-posix-filesystem-adapter-daemon/src/live_owner.rs)
shows topology health. Neither check reads every copy.

Use three separate answers in text and explicit `--json` output:

| Question | Authority and limit |
| --- | --- |
| Which members are present? | Label inspection or the admitted owner's topology. Qualify `health` as membership, identify the source and report missing members. A label-only inspection reports data protection as unchecked. |
| What must this dataset survive? | The authenticated binding above. Report the active policy even when a check fails. Do not copy the Pool's redundancy field into every dataset. |
| What did the last check find? | The [scrub or repair result](#report-what-scrub-actually-checked) for its exact view. Show scope, completion, failures and unchecked work. An unreadable block alone cannot identify a bad replica. Show a later verified repair separately. |

For example, after a failed mounted check, show **membership: 2 of 2
present** alongside **last file scrub: failed, 1 unreadable**. A clean
volume scrub cannot clear that finding. Do not infer the health of a
snapshot from a live file check, even when both refer to the same chunk.

Have the owner capture the selected view and completed observations in
one typed reply. Bind each result to the Pool, dataset or walk scope,
root, policy revision and roster. A late result belongs to its original
view. Label it historical after a change. If no matching evidence remains,
report unknown. Preserve the difference between a failed check and a
failed status request. A successful status request need not mean a clean
scrub.

Keep bounded summaries in the owner, not one list of receipts per query.
Charge them to the reporting budget. On eviction, restart or handoff,
drop unsupported claims rather than reconstructing them from labels.
Status must not start a walk, repair data or poll every site. Page detail
under the same view or ask the caller to restart the query.

## Protect what makes the data reachable

Give each selected view a set of allowed failures, including no loss. For
any dependency `x`, apply this rule:

```text
required(x) = union of the failure cases of every retained view that needs x
for each case in required(x): x must still be recoverable in that case
```

Union the **cases**, not the failed devices within unrelated cases. Surviving
either of two individual failures need not mean surviving both at once.
Check the complete data path: authenticated bootstrap and selection records,
catalog path, typed root, map, receipts, data, and any log or replay state
needed to recover an acknowledged operation. Check required residency and
access constraints as well. If a shared dependency cannot satisfy both
views, split it where safe or refuse the combination. Don't use the maximum
copy count as a proxy for these checks.

Pool labels must identify the Pool, topology and how to find and verify
the selected root **before** reading a dataset policy. Protect this bootstrap
and the common root for every dependent view, including retained snapshots.
An empty Pool still needs a readable bootstrap. Publish stronger coverage
before or with the first reference that needs it. Never acknowledge a
protected write behind a weaker locator, selector, reservation record or
intent log. Keep the bootstrap independent of the root filesystem's data
policy. Charge common metadata once, with its own progress reserve.

A missing private dependency of a weaker sibling must not force a rollback
of the Pool. Authenticate the common state first, then isolate the unavailable
view and retain its space and pins. Allow independent reads only with proof
of separation. If the allocator, selector, shared replay, or writer fence is
uncertain, block mutation across that scope. If even read independence
cannot be established, refuse the affected import. Until recovery can make
this distinction, **refuse mixed-policy creation** rather than promise
isolation it cannot deliver. See the [three-member cutover](design/mixed-dataset-recovery.md)
for the catalog and receipt binding, missing selector cases and what a
read-only inspector can establish when a disk disappears during selection.

[DatasetProtection.v](../proofs/local-root/DatasetProtection.v) uses the
[existing loss and distinct-index model](../proofs/local-root/EcFailureEnvelope.v).
`exact_shared_obligations` proves that checking common dependencies against
the union and private dependencies against their own cases is equivalent to
checking each view end to end. `combine_groups` permits grouping those checks
by subtree. The examples distinguish two disks at one site from two sites,
and keep a snapshot's obligation after the live view changes. These proofs
assume complete dependency lists, accurate topology, valid fragments and
correct failure masks. They do not prove actual discovery, full-width writes,
consensus, atomic selection, media persistence or the Rust implementation.

Implement that rule incrementally. Keep authenticated counts by obligation
class in the selected subtree. Update counts on first and last references
in the same transaction as the reference change. A common page inherits
its dependents' obligations. Reuse an unchanged summary only under its exact
identity and validated topology. Bound admitted policy classes and case
expansion by available metadata and verification credit. For ordinary
single-level separation count distinct domains directly. For a stripe
surviving any one site, check the worst loss of indices in any site. For
combined failures require exact coverage or a proved conservative reduction.
A truncated enumeration proves nothing. Never walk every dataset or every
possible failed node set on a normal write.

### Check one recovery route end to end

Surviving data does not guarantee service after a site loss. Suppose a
locator has copies at A and C, and the payload at B and C. Lose C. If A
and B can still exchange votes but cannot fetch each other's stored bytes,
the locator survives, the payload survives and two voters can communicate.
Neither candidate can open the view. This is a combined site and storage
link failure. Test it separately from losing C with both routes intact.

For each failure scenario where the dataset requires service, find **one
candidate that can finish recovery**. A candidate identifies an owner and
one compatible plan at an exact committed frontier. Different scenarios
may use different candidates. For each candidate check:

1. Can this owner establish the decision through the surviving voters,
   fence its predecessor and reach all the voters needed to resume service?
2. With lost **and inaccessible** members removed, can it verify every
   shared and private dependency? Count distinct valid shard indices per
   object. Include any permitted relays in the route and its cost.
3. Can the required participants finish takeover and replay with their
   reserved space? Check all unapplied edits, not just the first one.
   Require the proposed [fixed-roster reservations](../openspec/changes/design-verified-tidefs/cluster-protocol.md#reserve-replay-space-for-clustered-filesystem-edits).
   A choice among recovery candidates does not relax admission on any voter.

Check alternative complete paths separately. A usable snapshot without
its required journal suffix cannot be combined with a suffix based on a
different snapshot. When one operation requires multiple views, use the
same plan and price the combined work. A candidate that could take over is
not a grant. At recovery, establish actual authority and revalidate the
selected route before serving. Without a viable route, refuse the service
promise. Report physical survival separately. Do not select older data.

**Cost.** On a small roster, scan the affected dependencies directly. For
repeated checks, assign one bit per candidate in a fixed order. At a leaf
set the bits for candidates that can reach enough verified parts. Intersect
the masks up the tree, then intersect with authority and funding masks.
Test for a nonempty result **last**. With `r` candidates this costs `r` bits
per cached subtree per scenario. Each child costs `ceil(r / word_bits)`
word intersections. Reuse unchanged subtrees only under the same verified
placement, topology, access rules, candidate order and failure scenario.
Invalidate affected summaries on any change, including loss of a route.
Keep voter and funding checks current outside those cached data masks.
If the table would exceed budget, scan on demand or decline qualification.
Do not silently skip a scenario or poll the fleet on each write.

[RecoveryRoutes.v](../proofs/local-root/RecoveryRoutes.v) checks the subtree
intersection and proves that a passing candidate covers both paths under
the physical loss. It assumes correct route, takeover and funding inputs.
It does not prove election, replay capacity, service time or site isolation.

#### Check both voting sets before changing sites

**A fourth voter does not require a fourth site.** Consider the planned
[block replacement](CLUSTERED_BLOCK_OPERATIONS.md#replace-one-original-voter).
Call the continuing voters A and B, the retiring voter C and the incoming
voter D. The voting sets are ABC and ABD. Put A, B and C at different
sites. Putting D at C's site leaves A and B in both sets if that site
fails. Putting D at A's site leaves B and C after losing A's site.
That pair is a majority of ABC, but only B belongs to ABD.
Even a complete copy of the volume on each survivor cannot fix that.

For datasets that require recovery after any one site loss, qualify the
decision group **before** committing a replacement intent. This is a
design requirement, not a check provided by today's cluster setup.

1. Get the exact original and proposed sets from [membership](../crates/tidefs-membership-epoch/src/block_cutover.rs).
   Bind each seat to its verified incarnation and site, including the
   candidate. Do not infer independence from different endpoints, disks
   or credentials. Check all affected datasets' requirements. A local
   Pool needs no voting group. A node cannot relax a dataset's policy.
2. With one site per voter and otherwise intact routes, require three
   distinct sites **within each triple**. This is exact for retaining
   both majorities across any single site loss. A voter already unable
   to reply breaks this guarantee: losing one other voter in its triple
   leaves at most one. That is different from asking whether today's
   voters can still commit. For correlated failures or routes that change
   on failover, check each scenario and recovery candidate separately.
3. For a particular joint round, count only the replies usable by that
   candidate in that round. The minimal sets are **AB, ACD and BCD**.
   Count a shared seat once in each set it belongs to. Never combine
   different leaders' observations. Use the same rule with predicted
   arrivals for planning only: if replies are in flight together, the
   first possible majority in each triple arrives with its second reply.
   The later of those two times limits the joint round. For A, B, C, D
   at 1, 80, 2, 40 ms respectively, the limit is 40 ms, not 2. Compare
   with actual durable replies, retries and time to resume after a cut.
4. Feed that result into the [whole-route check](#check-one-recovery-route-end-to-end).
   Recheck topology and the exact plan before [recording intent](../crates/tidefs-pool-log/src/voter.rs).
   If a change invalidates a saved plan, retain the hold and reconcile
   the committed phase. Do not rewrite the intent, force a new roster,
   or treat a qualifying set as a vote. Keep [consensus](../openspec/changes/design-verified-tidefs/cluster-protocol.md#membership-ownership-and-cache-domains)
   responsible for actual elections and commits. During joint membership
   only A and B satisfy `holds_service`. The operator's
   [maintenance path](../crates/tidefs-pool-log/src/write_rpc/acquire.rs) is distinct.
   No holder resumes under the joint configuration.

Use the two fixed triples directly. For a larger majority group of `n`
distinct seats, tally eligible voters by site in one pass. Subtract the
largest site count from the eligible total and compare with `floor(n/2)+1`
for **each** set. Keep the denominator fixed. This costs one counter per
represented site, not a scan of all disks per write. Cache only the static
group layout under the exact membership and topology. Refresh eligibility,
routes and budgets. If the mapping is incomplete, refuse qualification.

[SiteLoss.joint_shapes and joint_after_any_site](../proofs/cluster-delegation/VoterReplacement.v)
prove the joint reply rule and single-site test for a fixed set of eligible
voters before the loss. On Linux, an enumeration using `BlockVoting::sets`
and `holds_service` from `71309142a` checked all three retiring slots and
16 reply masks. For each retirement, assign each seat one of four labeled
sites, try all 16 eligibility masks and remove each site in turn. Across
49,152 cases, accepting any two voters would admit 13,500 false majorities.
Requiring three would refuse 2,700 valid ones. The per-triple site check
matched all 12,288 groups of four cuts. With all voters eligible, 144 of 768
assignments passed every cut, 72 with C and D together. This exercises the
Rust membership projection, not real sites, elections or acknowledged I/O.

#### Which journals protect an acknowledged write?

**Mirroring a Pool member cannot protect a write that hasn't reached it.**
Put voters A, B and C at different sites. A leads. C misses a write. B
persists it and replies, but misses the next message announcing commit.
A commits, applies and returns success. Lose A. B and C can recover the
write together even though neither member has it. But if B's only journal
disk fails with A, neither surviving member nor C's journal has the bytes.
This second loss exceeds the [reference one-voter guarantee](../openspec/changes/design-verified-tidefs/cluster-protocol.md#replication-client-coherence-and-fencing).

The [block record](../crates/tidefs-pool-log/src/volume.rs) includes the data.
[Journal append](../crates/tidefs-pool-log/src/disk.rs) syncs the entries and
publishes their end separately from the local commit index. On restart,
[replay](../crates/tidefs-pool-log/src/voter.rs) stops at that index. Keep
the later entries for consensus to reconcile. Never promote a surviving
tail to committed data on its own. A [member rebuild](../validation/clustered-ublk-cut/README.md#rebuild-a-stopped-voters-member-disk)
needs the original journal and verified seed. The member cannot rebuild
its journal. A journal ID proves neither freshness nor commitment.

**Proposed admission rule.** For a stable group of `n` distinct seats where
any `q` can supply the durable appends, check every failure case required
by the dataset. Count `b` seats whose append would **not** leave a complete
path to this prefix's bytes in that case. Count a seat once even if two
failures hit it. Include the journal, its binding and all required base
content. A missing proof earns no credit. If `1 <= q <= n`, the minimum
number of surviving paths over all possible reply sets is
`max(0, q - b)`. The worst set uses broken paths first. Require at least
one. This counts seats, not independent failure domains or erasure shards.
For shared dependencies, apply the same failure to every path that uses
them. If a path depends on which other seats replied, check the permitted
sets and [complete recovery routes](#check-one-recovery-route-end-to-end)
directly. The count proves neither a majority nor permission to serve.

With one self-contained voter per site and a majority of two out of three,
one site loss removes at most one append. To cover **one site plus one
other disk** with the same reply rule, every seat outside the failed site
must keep its path through that disk loss. Protect the journals as well
as the bases. Alternatively, three
durable appends on independent paths would leave one after two losses,
but success would wait for the slowest site and stall if any site were
missing. That still wouldn't restore two votes. Don't change the election
threshold, infer a third append from the roster or wait for a follower to
apply the very entry its reply must commit.

Pool placement must qualify the group **before** accepting the policy.
For a shared log, cover the union of the retained datasets' failure cases,
including while an edit is unapplied. Use the same rule for files and
volumes. Keep local-only placement free of Raft work. Scan a small roster.
For repeated checks on larger groups, cache a seat mask per relevant loss
domain and combine losses with bitwise OR and a population count. This
shortcut requires that each broken path already fails under at least one
constituent loss. If two losses together can exhaust a mirror, evaluate
the combined cut instead. For `d` cached domains and `k` losses this costs
`d * ceil(n/64)` words and `O(k * ceil(n/64))` word operations per cut.
Fall back to the walk when masks exceed the budget or change too often.
Recheck on membership, topology, binding or protection changes. Before
retiring any old path, prove the replacement covers **already acknowledged**
prefixes. Today's full log refuses prefix purge.

[AcknowledgedCut.every_set](../proofs/cluster-delegation/CommittedPrefix.v)
proves the count for a fixed survival predicate, not physical placement or
Raft. The Linux [quorum test](../crates/tidefs-pool-log/tests/quorum.rs)
`surviving_journal_recovers_a_write_neither_follower_applied` exercises
the A/B/C sequence. Only A's member recorded the write. B refused to open
without its journal. With their original journals, B and C elected a leader
and returned the acknowledged root and all 4,096 bytes without resubmission.
This uses regular files and an in-process transport, not independent sites,
a power cut or a mounted volume.

## Turn intent into a durable placement

1. **Inventory.** Nodes provide stable device identities and incarnations,
   geometry, verified persistence capabilities, health, usable extents,
   allocation limits and current service load. Membership supplies the
   admitted device-to-node, rack and site mapping and fencing epoch. Collapse
   aliases. Unknown topology cannot establish separation. The [local
   admission rule](../proofs/local-root/LocalPoolFailureDomain.v) knows only
   device identity. Local requests for node or site protection must fail,
   not start a cluster service.
2. **Choose.** Use one [planner](../crates/tidefs-placement-planner/src/lib.rs)
   over the resolved layout and eligible inventory. Apply [hard limits](#find-targets-without-scanning-the-fleet)
   before ranking and recheck the complete assignment. A ring's second pass
   can return `separation_maintained = false`; that is not permission to
   reuse a required domain. Include exact shard roles. Verify device identity
   after resolving a route. Never multiply a cluster replica count by a
   node's default mirror width. Nested coding requires an explicit layout
   and its own end-to-end failure check.
3. **Fund.** Quote each target's actual aligned payload, framing, receipts,
   changed map and catalog paths, selection, replay and release work. Hold
   the per-device ranges and generation credit as [one admissible set](design/pool-writeback-and-reuse.md#keep-every-accepted-write-payable)
   before accepting bytes. For a two-copy write on disks with 9 and 1 free units,
   at most 1 unit fits before overhead, not 5. Price a reservation against
   the same placement rules as its eventual spend. Distinguish quota,
   exhausted space, missing protection, stale authority and uncertain I/O
   in status, even when a carrier maps two failures to the same errno.
4. **Install.** Bind each immutable reference to its protection revision
   and exact object identity. The receipt binds logical digest, geometry,
   target identities and roles, physical births and placement epoch. Carry
   the binding once in an authenticated parent or batch where possible.
   Revalidate the receipt against that binding, not the current default.
   A receipt locates bytes. A reservation, prepared receipt or copy completion
   cannot select them. Preserve the [ordered publisher](design/pool-writeback-and-reuse.md)
   and the [writeback and log rules](design/transaction-writeback.md).
5. **Reply and recover.** Require the operation's full dependency cut and
   durable selection or an admitted replay path with equal protection.
   Clustered work also needs the committed decision and current writer fence.
   A failed or lost reply can follow selection: fence uncertainty, reconcile
   by operation identity, and do not assume the predecessor won. On reopen
   follow the selected references and verify the actual placement. Never
   replan old reads, scan for substitute bytes for a required receipt, or
   hide a broken selected root by returning an older generation.

Keep physical lookup and authorization distinct. A reader may choose a
nearby verified replica or decode sufficient valid shards. Scrub must report
missing, damaged and unchecked targets. Repair must prove the replacement
meets the policy and preserves every retained view before changing locators.
Read-only inspection never repairs. Quorum without placement, or surviving
bytes without current serving authority, cannot authorize a writer.

### Bind every selected key to one physical member

At `3edbe93a9` the [local Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
projects the first eight bytes of each 16-byte device GUID to a planner ID.
Consider two distinct GUIDs with the same prefix. Even a **one-copy**
decision can be ambiguous. [Replay receipt creation](../crates/tidefs-placement-planner/src/lib.rs)
finds the first matching device. `receipt_from_decision` collects a map by
that ID, losing one of the two indices. A check for duplicate keys *within*
the receipt cannot detect this. The removal path already rejects ambiguous
IDs across the roster. This is a source finding, not an observed miswrite.

**Current format.** Make the Pool check the same invariant once when it
admits a roster for mutation. Check full GUIDs, distinct backing identities
and one-to-one replay IDs separately. Include missing members from the
durable roster and both sides of any replacement that can still be named
in the same lookup. Check the prospective set before initializing a new
member, writing a lifecycle marker or opening for writes. Retry a generated
collision within a bound before persisting the ID. Never regenerate an
existing identity. Ambiguity is a topology error, not insufficient space.

Keep the checked mapping with the pinned roster. For small sets compare
the pairs directly. At scale build a sorted `(key, member)` array and check
adjacent keys in `O(n log n)` total time and `O(n)` space. Resolve a target
in `O(log n)` or carry a checked roster slot through both receipt builders.
Require the exact eligible member and incarnation at that slot in this
revision. No fallback to a different candidate, even one with the same key.
Do not rebuild the map per object. For a larger distributed roster, use
slots scoped to an authenticated roster or subtree revision, not globally
unique GUID prefixes across all sites. Preserve the full identity in the
durable binding. A slot alone cannot survive an epoch change.

**Reopen.** Resolve existing locators by full GUID, never by prefix or
current rank. Verify the replay projection against that same ordered target,
including its role, shard and epoch. Preserve strict read-only access where
the original receipt and held member still establish the binding. Never
infer uniqueness from the surviving subset. The [native singleton reader](../kmod/src/ordinary/placement.rs)
already checks the full held GUID as well as the replay prefix. Retain both
checks in lockstep with the [writer](../kmod/src/ordinary/publish.rs).

**Failure domains.** A compact domain key has a different rule. Two disks
in the same real domain must share a key. Otherwise two racks at one site
could satisfy a two-site mirror. For exact feasibility require the converse
too: do not merge distinct sites. `DeviceHealthCapacity::failure_domain_key`
uses the rack for a datacenter and [node placement](../crates/tidefs-placement-planner/src/node_placement.rs)
can substitute a rack or node for missing evidence. Neither establishes
site separation. Keep local placement device-only. In the cluster, use the
verified mapping at the requested level. Unknown membership cannot prove
separation or a permanent shortage. Check actual domains again before
admission and report current exposure separately from the original promise.

[TargetIdentity.v](../proofs/local-root/TargetIdentity.v) proves that a
key-only resolver for every distinct member exists exactly when the keys
are unique. Under that condition reordering the lookup table preserves the
ordered targets. `preserves_separation` checks strict separation when keys
never split a real domain. `exact_partition` also rules out false refusals
when they never merge domains either. Both assume verified identities and
complete domain facts within one view, not proof of physical independence.

### Check repeated keys before reserving receipt generations

At `618f9092f`, [PoolRuntime](../crates/tidefs-pool-runtime/src/lib.rs)
passes `(ObjectKey, bytes)` pairs to `try_select_shared_checkpoint` for
both files and volumes. The [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
uses `prepare_prepublication_batch` to merge repeated keys with equal
bytes. For an existing key it checks current bytes and takes the current
receipt as the one to expect at readback. This detects a receipt change
during preparation. It does not tell the Pool which dataset policy the
caller expected on entry.

For example, a stale preparation names key K under revision 4. A rebuilt
batch incorrectly asks for the same key under revision 5. The bytes,
width and ordered target list can match. One receipt cannot prove both
births. Checking revision 4 at readback cannot recover a discarded request
for revision 5.

**Carry the binding into the existing keyed preflight.** Have the runtime
attach the [immutable birth scope](design/mixed-dataset-recovery.md#bind-the-policy-once-and-verify-it-at-every-use)
and required protection to each dependency before flattening it into a
batch. Use a borrowed reference into the pinned plan. Give shared records
their own binding. A [permitted clone share](#keep-shared-bytes-protected-after-promotion-or-rollback)
retains the original birth. Check the right of each consumer to share it
before merging, even when both references came from the same caller.

1. Within one Pool and I/O class, require every occurrence of a key to
   agree on bytes and binding. Refuse a conflict before any append,
   including the marker that `refill_receipts_for_raw_checkpoint` can
   write **before** the shared checkpoint call. The same check applies
   to dependent parents as soon as their inputs are known. Do not retry
   a conflict through the serial path or give it a second map entry.
2. For an existing key, compare its verified receipt and payload against
   the request before accepting reuse. Check physical birth, generation
   and targets against current authority. A missing required receipt,
   unreadable record or pending deletion is not evidence of a free key.
   For a proven new key, use its binding for the quote, the funded target
   slots and `receipt_from_decision`. A clean batch decline carries these
   requirements into fallback. An uncertain publication requires recovery.
3. Keep the existing barrier and strict readback checks. Return results in
   original input order, including repeats. Recheck the selected view and
   writer fence before publishing. A slot number from a previous batch
   cannot identify a dependency after reopening or rebuilding a plan.

For `n` references and `u` distinct keys, extend `expected_payloads` in
place. The ordered map needs `O(u)` entries and `O(n log(u + 1))` key
comparisons, plus the bytes compared. Do not copy payloads or build a
second index for bindings. For a single key compare directly. For inputs
already in key order, a checked adjacent run suffices to find conflicts.
Keep the map for unordered input and for lookups needed by parents.

[ReceiptBatch.one_per_key and verify_exact](../proofs/local-root/TargetDispatch.v)
show that after checking duplicates, one receipt comparison per distinct
key in a fixed view gives the same result as checking every request. The
model assumes exact identities and verified observations. It does not
remove a barrier or let a preflight read stand for a later readback.
A separate check exhausted batches of length 0–4 over two keys, two byte
values and two bindings. Each key could lack evidence or have any one
of the four values. All 117,025 cases agreed. Keeping the first binding
when bytes matched let 1,208 invalid cases through even with full receipt
checks on retained requests. Checking bindings on merge but only bytes on
reuse let 1,216 invalid cases through.

### Group writes without changing their targets

At `ede500d6d` the [shared checkpoint](../crates/tidefs-local-object-store/src/pool/mod.rs)
chooses one or two member indices and budgets every dependency on each.
That shortcut relies on the current uniform layout. Do not extend it to
mixed policies by taking the union of the payload targets or by issuing
everything to the members selected for the common root.

For example, the Pool assigns a scratch file page to A and a volume page
to B and C. Swapping the file write with the volume write on B preserves
the number of pages per member and copies per object. Both receipts would
still point at the wrong bytes. Even when A and B are interchangeable at
planning time, they are not interchangeable after reservation.

**Group commands, not policies.** For each preparation phase number the
funded writes from zero. Each slot fixes the object and protection binding,
stored bytes, role, target incarnation, reservation and range. Give common
records their own slots. Keep this table immutable for the attempt. Build
commands by reference to the slots, not by copying payloads or constructing
new placement decisions in a worker. Queue adjacent writes together only
within the permitted ordering and barrier boundaries. A shared syscall
does not authorize a shared allocation or a common receipt.

Before submission, check the final queues against that table. Each slot
must appear exactly once, in bounds, on its actual reserved destination.
Check destination identity from the queue binding, not a second copy of
the planned name. Exclude already verified reusable dependencies from the
new writes only with the original reuse evidence. Keep that evidence in
the publication check. A grouping mismatch is an internal error, not a
reason to try a weaker layout. After submission require [complete durable
coverage](design/foreground-storage-redesign.md#check-a-split-write-on-every-required-target)
for each slot even if the device splits commands. Retries reference the
same obligation; they cannot satisfy a different slot.

For tiny plans walk the slots directly. For many writes count and scatter
slot indices into contiguous runs by active destination, preserving order
within each run. With dense local destination IDs, `n` slots and `d` used
destinations this takes `O(n + d)` work and index space. Verify with a
single word for a small batch or `n` bits and a checked count for a large
one. Never size a table by the largest physical device ID. If scratch space
is short, keep the direct walk before submission. Switch only if saved
queue and barrier time covers the extra indexing, waits and memory.

[TargetDispatch.v](../proofs/local-root/TargetDispatch.v) proves that the
three checks (count, distinct slots and valid routes) accept exactly the
permutations of the planned writes. Its list check is a reference for the
bitmap, not the production algorithm. This assumes a correct plan and
slot bindings. It proves neither legal ordering nor device completion.

### Report what scrub actually checked

**Start from the selected reference.** In the [mounted overwrite check](../validation/local-dataset-identity/README.md#which-payload-does-the-receipt-protect)
the old and new pages of one file passed strict reads on different members.
Neither page had a mirror. A current receipt answers where a key lives,
not whether the selected file or volume still references that key.

Keep the [volume walk](../crates/tidefs-pool-runtime/src/volume_scrub.rs)
and [file walk](../crates/tidefs-local-filesystem/src/content.rs) responsible
for their own logical structure. A volume payload referenced by two leaves
can count twice in the walk. Neither that count nor a file receipt alone
proves that two physical copies passed. Preserve the [Pool mirror check](../crates/tidefs-local-object-store/src/pool/mod.rs)
that requires both distinct targets and the expected digest. Move the
choice of checks from the Pool default to each pinned reference.

Start each object with its authenticated receipt and expected role list.
Reject a missing or contradictory binding before reasoning about targets.
Keep one result per exact slot, keyed by receipt identity, role, member
incarnation and physical birth. A repeated completion cannot fill another
slot. Report verified, damaged, missing and unchecked separately. A timeout
is unchecked, not proof of damage. Preserve the I/O error. If a parent
cannot be decoded, report the unwalked subtree as incomplete, not zero
missing targets. A completed check describes the pinned view, not a newer
live root or the state of a disk after the check.

For each required failure case, including no loss, remove the affected
slots. Count distinct usable shard indices twice: first among verified
slots, then among verified **or unchecked** slots. For a mirror every copy
has the same index and the decode threshold is one.

| Result against the decode threshold | What the report can say |
| --- | --- |
| Verified count reaches it | Enough verified inputs for this case. Still check reconstructed bytes and the rest of the dependency path. |
| Even the second count falls short | Insufficient inputs from this placement in this case. A hypothetical loss is not a present outage. |
| Otherwise | Unknown. Finish checking the remaining slots or report incomplete coverage. |

[PartialScrub.v](../proofs/local-root/PartialScrub.v) checks both bounds for
one fixed receipt. They are exact for the shard-count test when each unknown
can independently pass or fail. Project a device or site loss onto **all**
its slots. One good mirror copy and one unchecked copy suffice now but not
to prove survival of losing the good one. Full scrub success requires every
expected target and logical check to pass, not just enough for decode.

Use small slot masks per active object. Stream a bounded number of objects;
batch physical reads by member and offset within the existing service limits.
If the exact-result cache fills, reread and count the extra I/O. Report
logical references, target checks and actual reads separately. Do not claim
a global unique-byte total from a bounded cache.

**Repair is a separate write.** Before spending space, bind the verified
source and damaged target to the selected receipt. Stage a replacement at a
fresh birth. Under the selecting owner, compare the exact old binding again
and recheck topology, writer authority and retained views before publication.
An overwrite with identical bytes and a new receipt still invalidates the
proposal. Discard stale work only after terminal I/O and reconciliation of
any uncertain selection. Follow [retirement by physical birth](../proofs/local-root/EcRepairRetirement.v)
for the old targets. Report the new placement only after selection and
verification; do not rewrite the original scrub result as clean.

#### When can a whole Pool pass?

**Do not combine the last successful command for each dataset.** Today
[`pool scrub`](../crates/tidefs-local-filesystem/src/vfs_engine_impl.rs)
checks mounted filesystem content. On a [shared owner with one damaged
volume copy](../validation/mounted-repair-workers/README.md#one-bad-volume-copy-beside-a-clean-file),
that check correctly passed while `volume scrub` failed. Keep both
commands and their exit codes. Name the checked scope in both output
formats. A future whole-Pool check needs its own explicit request.

1. **Pin one view.** The Pool owner starts one job against a selected
   catalog and roster. Enumerate the live roots, retained views, shared
   metadata and recovery dependencies from that selection, including
   datasets without a mount or attachment. Dispatch each logical walk to
   its engine. If a parent cannot be walked or an engine only checks
   logical reads, report incomplete physical coverage.
2. **Track obligations, not reply counts.** Assign disjoint positions to
   required checks. Bind replies to the job, view, batch and position.
   Reuse a physical observation only for identical evidence as above.
   Repeated success for one position cannot fill another. A terminal
   failure stays visible regardless of completion order. Preserve known
   failures even when some checks remain incomplete.
3. **Bound the work.** Start inline. For a batch of `B` checks use `B`
   seen bits and a failure flag alongside the work descriptors. Join all
   workers and account for missing replies before reusing those slots.
   Retain the batch result and bounded findings. Budget the walk stack,
   pinned bytes, I/O and worker credits separately. If a remote batch
   cannot finish, report incomplete rather than dropping a site.
4. **Pass only after enumeration ends**, every required position has
   returned and no check failed. A restart without proof of that exact
   job's progress starts a new check. Neither a repair nor a new write
   can change what passed on the pinned view.

[PartialScrub.v](../proofs/local-root/PartialScrub.v) checks the pass rule
(`WalkCoverage.full_walk`) and proves that combining completed disjoint
batches preserves it (`retire_wave`). The model assumes correct routing
and enumeration. It does not prove that the walks visit every dependency.

## Find targets without scanning the fleet

The [planner](../crates/tidefs-placement-planner/src/lib.rs) currently builds
and sorts a ring of up to 4,096 positions per eligible device in `build_ring`.
The [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs) also has a
short path for fresh single copies and [uneven mirrors](#which-targets-keep-the-remaining-grants-payable). For the general
case, separate **can this assignment work?** from **which legal assignment
do we prefer?** The following is the target algorithm for new placements,
not a different reader or a claim about current cluster support.

### Exact case: nested limits and interchangeable targets

Work on one verified allocation view. Collapse aliases before counting.
After funding common costs, suppose each disk can take one part of any size
up to its quoted limit. The limit includes framing, alignment and the actual
usable run; it is not total free space. All parts have the same requirements
and no two choices compete for a further shared resource. Ignore ineligible
disks. If fit has gaps, use exact per-request eligibility, not a maximum.

Build a hierarchy of disjoint children, such as site, rack, node and disk.
Set an upper bound on the number of parts per domain. For distinct sites,
cap each site at one. For `4+2` with six distinct indices recoverable from
any four and a requirement to survive any one site loss, cap each site at
two. No extra copies count toward this calculation. A policy covering other
losses needs [the full loss check](design/foreground-storage-redesign.md#check-erasure-placement-against-the-losses-the-policy-names).

For a requested size `s`, a disk contributes one slot if it fits, zero
otherwise. A domain contributes `min(cap, sum(child slots))`. Group many
siblings in a balanced binary tree using the maximum supported request
width as the cap on artificial branches. Clamp larger real caps to that
width too. Keep all real domain boundaries. Never consult a narrower index
to reject a wider request.
A request for `w` targets fits exactly when the root contributes at least `w`
slots. For each branch receiving `n` parts with child counts `L` and `R`:

```text
low  = max(0, n - R)          # left must take at least this many
high = min(n, L)
left = clamp(preferred_left, low, high)
right = n - left
```

Skip zero requests. Repeat down to the actual member identities. Assign
the distinct shard indices in canonical order and verify the resulting
receipt plan. For example, sites A, B and C with disk limits `[9,9]`, `[6]`
and `[4]` can place three site-separated copies of size 4. At size 5 three
disks still fit, but only two sites do. More attempts on the ring cannot help.

### Avoid a scan for every size

A singleton needs just the normal eligibility check. For a small roster use
a flat array in topology order and compute counts bottom up. For a large
active class, cache a short descending array of limits at each branch.
Merge the two child arrays, keeping only the largest `cap` entries, **including
ties**. The number of entries at least `s` is exactly the slot count. In the
example, the top array is `[9,6,4]`, not `[9,9,6]`. One changed disk affects
only its ancestor path. A change to a shared receipt cost or membership can
invalidate a whole class; don't reuse an old negative answer.

With maximum indexed width `W` and tree height `h`, a changed leaf costs
`O(W h)` to refresh. A request visits at most `O(w h)` nodes, with a binary
search of at most `W` entries per child. A short linear search may be cheaper.
Budget up to `W` entries per internal node per active class. Share an index
only across equivalent caps, eligibility and cost functions. Don't build
one per dataset, size or object. Use [measured payback](design/adaptive-storage.md#control-the-total-cost-not-one-counter)
including refresh work, misses, memory and writes per topology revision.
Validate the built index against the same immutable view before replacing
the scan. Eviction removes no reservation. A very wide request still pays
for every selected target.

For a first preference, split proportionally to committed usable weights,
rounding the fraction by a deterministic hash of placement key, branch and
placement epoch. Use checked integer products and explicit tie rules. With
zero total weight use the slot proportions. Clamp every split. Do not mix
live queue samples independently at each replica. Fix canonical tree shape,
weights and seed for a decision, or replicate the exact verified assignment.
Test skew after clamping, repair concentration, and the cost of changing
weights. This rule makes no claim of optimal balance or minimal movement.

[TargetSearch.v](../proofs/local-root/TargetSearch.v) checks the count,
constructive split for any preference, distinct targets on a unique roster,
and equivalence to the truncated arrays given a sorted, multiplicity-preserving
merge. Its recursive picker is a specification. The indexed implementation
must skip empty branches and use cached child counts to get the stated work
bound. The proof does not check physical aliases, the merge implementation,
role symmetry, pricing, real failure independence or reservation races.

### Rank targets by the waits a sync must finish

Suppose three eligible sites quote `(prepare, select)` times of A `(1,4)`,
B `(4,1)` and C `(2,4)` ms. Each stage runs in parallel across a chosen
pair and waits for both. Selection follows verified prepare. Adding each
site's times picks A and B. That pair takes **8 ms**. A and C take **6 ms**.
The slowest participant can change between stages.

**First check whether placement can change either wait.** At `6406d3ea7`
[Pool::plan_pool_wide_placement_with_credit](../crates/tidefs-local-object-store/src/pool/mod.rs)
uses the ring for mirrors. The shared raw mirror checkpoint fixes members
0 and 1. `select_shared_checkpoint` checks the prepare before selecting
the receipt. [Member syncs in the two stages](../validation/sustained-mirror-zvol/README.md#member-sync-during-receipt-selection)
occupied 36.794 s of a 62.152 s mounted volume tail. Ranking cannot save
either wait on that pair. The [first mixed layout](design/mixed-dataset-recovery.md#discover-the-common-decision-without-choosing-a-data-layout)
also fixes the common roster. Moving a payload does not move its selector.

For new allocations only, try this preference in the [common planner](../crates/tidefs-placement-planner/src/lib.rs)
under the [nested limits](#exact-case-nested-limits-and-interchangeable-targets).
Freeze a positive size, width, eligibility and two nonnegative costs per
member for one request class. Include dispatch, service and verification
up to each join. Use the same time units throughout. For a legal set `X`
minimize the following estimate:

```text
max(P0, max(prepare[i] for i in X)) + max(S0, max(select[i] for i in X))
```

`P0` and `S0` cover work independent of the choice running in parallel in
each stage. For example, include an already funded sibling's fixed waits
in a shared file and volume decision. Put serial work outside both maxima.
If only prepare varies, minimize that maximum alone. If both floors hide
all variation, keep the ordinary weighted preference. A fixed quorum, a
previously granted target or a required receipt cannot drop out of a wait
because a cheaper disk exists.

**Search without enumerating sets.** Sort prepare costs and `P0` ascending,
selection costs and `S0` descending. Begin at the first pair `(p,s)`.

1. Count slots for members with `prepare <= p` and `select <= s`. Apply
   every cap. Require the width and both floors to fit.
2. On failure increase `p` to the next value. Lowering `s` cannot help.
   On success remember the least `p+s` seen and its pair, then lower `s`.
   Increasing `p` at this `s` cannot improve the sum. Stop at either end.
3. Rebuild the eligible tree once for the winning pair and use the same
   clamped picker. Break equal sums by smaller `p`, then use the committed
   weights for the split. Recheck the [remaining grants](#which-targets-keep-the-remaining-grants-payable)
   and physical plan before reservation. If they conflict, discard the
   preference and run normal admission. A missed time budget is not `ENOSPC`.

For `n` members and tree height `h`, each member enters at most once as
`p` rises and leaves at most once as `s` falls. Process all ties before
testing a pair. With parent pointers update scalar counts along each
changed path. This costs `O(n log n + n h)` time and `O(n)` scratch for a
binary tree. Do not copy the tree for each pair. Skip the search on a
singleton or fixed roster. For small groups compare direct enumeration.
At fleet scale use a bounded candidate group from the capacity index,
not a per-write poll. The optimum then applies only to that group. Return
to the complete capacity search if it cannot supply a valid assignment.

[TwoStage.exact](../proofs/local-root/TargetSearch.v) proves that the
search finds a pair within any given budget exactly when a legal set fits
that budget. The model recomputes counts. An incremental walk agreed with
exhaustive pair search on 60,000 cases: two racks of two disks, cap one
or two per rack, each disk absent or priced in `{1,2,4}` per stage, floors
`(0,0)`, `(2,0)` or `(0,4)`. Of 59,292 feasible cases, 3,242 had **no**
optimal pair among those minimizing summed individual costs.

This estimates one decision, not throughput or p95. Do not add percentiles.
Use joint samples from comparable operations. Shared queues, interacting
grants, serial fallback and changes in load can invalidate the estimate.
Use one owner's bounded, expiring observations, never independent replica
rankings. Record the exact assignment for replay. Retain the weighted
choice if estimates are missing or stale, if predicted savings do not pay
for planning, or if concentration hurts other writers, wear or recovery.

### Refresh only the paths a debit changes

Two disks in a rack can each take eight units. The rack cap is one.
Spending eight on the first disk leaves **one** choice for the next
eight-unit part. Subtracting one from the cached count falsely reports
zero. The rack array is still `[8]`, but following the old child can spend
the first disk twice. Neither a count nor an unchanged array identifies
the next disk.

At `a6303fe7b` the [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
budgets common costs in `batch_member_credit`, calls
`plan_pool_wide_placement_with_credit` per absent object and debits the
chosen tails before the next call. Those calls can share a placement epoch
but **not** a capacity view. Caching `build_ring` by epoch would miss this.
The target design keeps the Pool in charge of all debits:

1. Pin the verified roster, domain caps, ranking inputs and cost class.
   Start with the actual limits **after** common charges and older holds.
   Bind the index to that allocation revision. A new receipt cost for
   every member is not a one-leaf change. Reprice the class or scan it.
2. Plan in the batch's private view. After each object, update every
   affected leaf before planning another. Check the route, full member
   identity and incarnation, previous limit and ordered revision. A limit
   can fall and return to the same value. A missing edit, stale route or
   changed class invalidates the shortcut, not the underlying reservations.
   Reconstruct the view including earlier debits, or restart the batch.
3. Keep untouched siblings. Clear cached arrays on the changed paths up
   to the root. Where an array is missing, combine both child counts with
   the original cap. Save those counts for descent at **this** request size
   and revision only. Skip zero-width branches. Use the same preference,
   tie order and child links as the full walk. A parent with an unchanged
   array still needs its new child links.
4. Recheck the plan against current authority and acquire the actual
   grants before acceptance. On conflict discard the private choices and
   retry from current quotes. Never install a speculative debit as a common
   index update. Publish a refreshed index only with its matching view.
   Keep pinned predecessors charged until release. A restart loses the
   index, not a hold, placement or replay obligation.

A negative answer for the next object need not rule out the batch. With
tails of eight and four, placing four on the first disk strands a later
eight. Try the other order or undo tentative choices in the bounded search
below. Never relocate an accepted obligation to make the example fit.

For `d` changed leaves in a fully indexed tree, let `u` count distinct
nodes on their paths, at most `d(h+1)`. Path copying costs `O(h)` per edit
given the route. Coalesce private changes to retain `O(u)` extra nodes
when no intermediate view is pinned. For one query, memoizing missing
counts costs `O(u)` scratch. Counting and picking visit `O(u + w h + 1)`
nodes, each with at most a search of `W` entries, assuming constant-time
preference and direct child access. Rebuilding all changed arrays costs
`O(u W)` when untouched siblings still have theirs. Rebuild only if
repeated queries justify it. If other arrays were evicted, charge the
additional descent. When changes cover most of the tree or memory runs
short, prefer the flat walk over maintaining both forms. If a complete
walk cannot fit the planning slice, use the [bounded fallback](#when-a-count-cannot-decide).

Count the work **outside** the picker. Today the Pool constructs a device
vector per call, [replay receipt creation](../crates/tidefs-placement-planner/src/lib.rs)
searches it for each target, and `receipt_from_decision` builds a map over
the candidates. Keep the roster lookup with the pinned view. Resolve and
verify just the selected identities for both receipts. Never infer a site
from a rack ID or use a short device key alone to identify a physical disk.
A faster picker does not remove a required all-member receipt write.

[TargetRefresh.v](../proofs/local-root/TargetRefresh.v) checks a path edit
against replacement by identity on a unique roster. It proves exact counts,
refusal and ordered targets against the full [search](../proofs/local-root/TargetSearch.v)
with any mix of valid and missing arrays. This assumes complete, ordered
changes and the nested, interchangeable case above. It does not check the
source of those changes, allocator concurrency, runtime costs or grant safety.

### Place several datasets against the same free slots

At `00191780a` the [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
reserves common costs in `prepare_prepublication_batch`, then chooses and
debits targets one object at a time. Keep that cheap first attempt. A later
miss can mean the first choice was bad. Suppose site A has one free disk
slot and site B has two on different disks. A single-copy file can take
any slot. A volume needs one copy at each site. Moving the file's tentative
choice from A to B fits both. If the file **requires** A, adding disks at B
cannot help.

**Proposed retry before admission.** Use this case only when all parts on
each disk cost one interchangeable slot there. Price the disk's slots after
alignment, receipts, publication, retained obligations and existing grants.
Require that any subset up to that count fits together. To certify shortage,
also prove no larger count fits. Each object has interchangeable parts, its
own eligible disks and nested domain caps. Different objects can use different
policies. Do not round unlike extents into slots to justify a refusal or mix
tentative choices with already accepted writes.

1. Give each object a private copy of its domain tree. Limit the edge from
   the source to its root by both width and root cap. Direct edges down, limiting
   each child by its cap. Connect each eligible leaf with capacity one to
   the **shared** vertex for that physical disk. Connect that vertex to the
   sink with the disk's slot count. Sharing site caps across objects would
   incorrectly forbid reuse of a site. Duplicating the disk balance would
   spend the same slot twice.
2. Seed this network with valid tentative assignments. Find a path from
   source to sink through unused capacity or backwards along assigned edges.
   Add one unit, undoing the choices on backwards edges. Repeat until every
   object has its width or no path remains. Break ties in stable policy and
   target order. Recover each object's disks from its occupied leaf edges.
   Recheck the complete plan, actual grants and unchanged view before issue.
   A flow is neither a reservation nor evidence that a replica is durable.
3. If stuck, take the shared disk vertices still reachable from the source
   as a proposed bottleneck `C`. Check it independently on the **full**
   pinned view. Disable those disks in each object's tree and recompute
   [its slot count](#exact-case-nested-limits-and-interchangeable-targets).

```text
forced(i, C) = max(0, width(i) - slots_outside(i, C))
shortage     = sum_i forced(i, C) - sum_{d in C} free_slots(d)
```

Only a **positive** shortage certifies that these objects cannot all fit
in this view. In the example the mirror needs A even though it can use
both disks at B individually. With the restricted file, two slots are
forced into A and only one exists. [TargetBatch.batch_bound](../proofs/local-root/TargetBatch.v)
checks this bound for any proposed set, using the existing tree and
[capacity sums](../proofs/local-root/RefillCut.v). It assumes correct
eligibility, identities and balances. It does not prove the search code.
A short search, stale quote or failed certificate is inconclusive. A joint
shortage alone cannot justify `ENOSPC` on each independent request. Split
optional batches and retry, never split a required atomic operation.

On small nodes keep the direct walk when it succeeds. For `p` parts and
`e` edges, repeated breadth-first search costs `O((p+1)e)` work and `O(e)`
space on the connected candidate graph. Bound graph construction too. At
fleet scale, expand only contested paths first, using a local snapshot of
grants, not a remote call per edge. A partial graph can produce a valid plan
but cannot supply the full outside counts. Budget the independent check or
use the [bounded fallback](#when-a-count-cannot-decide). Keep the retry only
where avoided stalls or missed placements repay its CPU, memory and latency.

**Small reference check.** Number the disks 0 at A and 1, 2 at B. Enumerate
all ordered pairs of requests with width 1 or 2, all eight eligibility masks
and B cap 1 or 2 per request. Vary each disk's free slots from 0 to 2.
Of 27,648 cases, 5,407 admitted a pair of legal subsets. Choosing the first
fitting subset in ascending lexicographic order for each request missed
381 feasible pairs. A separate breadth-first search matched enumeration.
Its unfilled width matched the largest shortage over all eight disk sets
and the shortage on the reachable set. These are model cases, not observed
write failures or a performance comparison.

#### Build one tree per placement class

Site A has one disk and B has two. Each disk has two free slots. Two
volume blocks each need one copy at each site. Two single-copy file
blocks also fit if they can use B. Restrict the file to A and both
datasets still fit separately, but together they need four slots at A.
Combining their eligible disks would hide the shortage.

On a retry, the shared Pool planner can shrink the [joint search](#place-several-datasets-against-the-same-free-slots)
without changing which batches fit. At `675351e27`, the [batch writer](../crates/tidefs-local-object-store/src/pool/mod.rs)
still plans and debits one object at a time. Group only **unissued** units
with identical width, eligible physical disks, nested limits and part
requirements. Different classes may have different trees. All must use
the same funded slot currency on each shared disk. Retain the mapping
from class and ordinal to the original object, dataset and policy revision.
Never widen eligibility, combine grant owners or change an issued target.

1. For a class of `n` units of width `w`, give its tree `n × w` parts to
   place. Multiply every per-unit cap by `n`, including the root cap.
   Each eligible leaf can take at most `n` parts. Connect all trees to
   **one** balance per physical disk. Check products and sums for overflow.
2. Run the same search, moving up to the smallest residual capacity on
   each path. On failure, multiply each class's forced count per unit by
   `n` when rechecking the cut. On success, read the integer count `q[d]`
   assigned to each disk for each class. Check the combined debit against
   the ledger. Give the classes disjoint ranges of the actual slots.
3. Check each class against **its own** `q`, never the original balances.
   Require zero outside its roster, exactly `n × w` slots in total and
   enough [tree supply](#plan-equal-units-across-nodes-and-sites) for all
   `n` units. Expand with one continuous cycle per class. Since the cycle
   uses all `n × w` slots and cannot exceed any disk's count, it uses
   exactly `q[d]` on each disk. Verify the resulting targets before issue.
   Keep the ordinal mapping through cancellation and recovery. Do not
   restart the cycle on a disk or renumber the remaining units.

For `G` classes of at most `D` tree entries each, the search graph takes
`O(G × D)` space instead of one tree per unit. Count construction and
validation still visit the input units. Expanding the intervals costs
`O(G × D + p)` for `p` parts, including the output. Use the direct walk
when it succeeds and the equal-unit split for a single class. If nearly
every object needs a separate tree, bound the search as above. Running
out of planning memory does not certify a disk shortage.

[`Grouped.exact` and `Grouped.realize`](../proofs/local-root/TargetBatch.v)
prove that feasible class counts and feasible individual assignments
imply each other, and that expansion preserves each disk's count. They
assume correct grouping and balances, not a particular search algorithm.
On the three disks above, vary each balance from zero to three. For each
of two classes independently vary size and width from one to three, all
eight eligibility masks and B's cap from one to two. The grouped search
matched enumeration in all 1,327,104 cases. All 69,856 successes expanded
to legal plans. Testing classes separately admitted 29,747 impossible
batches. Giving both classes the union of their masks admitted 76,142.

### How much space can each dataset use?

[`raw_data_append_credit`](../crates/tidefs-local-object-store/src/pool/mod.rs)
still uses the Pool layout. [PoolRuntime](../crates/tidefs-pool-runtime/src/lib.rs)
limits available space by that credit and subtracts outstanding claims.
The [filesystem owner](../crates/tidefs-local-filesystem/src/lib.rs) uses
the same physical limit for several datasets in `publish_dataset_space`.
`project_statfs` also applies logical limits and reserves. Changing just
the width in the division would still overstate what fits on uneven disks.

**Two copies need distinct members.** The Pool now caps two-copy credit
at `min(sum / 2, sum - max)` over eligible payload balances. Every pair
uses two bytes in total and at least one outside the largest balance.
With two members this gives the smaller balance. The existing member walk
keeps the maximum and a 128-bit sum after reserves and the first receipt.
It needs no allocation or second pass. Clamping before subtraction could
lose small members' credit. Receipt and generation checks still apply to
every required authority. The pair formula does not apply to erasure coding.

[`MixedSpace.mirror_credit`](../proofs/local-root/TargetBatch.v) proves
the bound exact for interchangeable byte slots and a fixed reporting
ceiling. Real records are indivisible. The [mounted check](../validation/local-fuse-quota/README.md#two-copies-on-uneven-members)
now refuses an impossible grant. The bound cannot establish that an extent
fits or that a reservation can survive the next publication.

**Wider local layouts.** On `5ca47fc92`, `replicated=3` on 512, 256,
64 and 64 MiB members reported 305,438,720 bytes available and granted
160 MiB. At least one of the three copies must land on the two small
members. Even empty, they can hold only 128 MiB between them. Checking
just the largest member would still allow `(256 + 64 + 64) / 2 = 192` MiB.

Use the [capacity profile](#answer-repeated-capacity-queries-without-polling-every-disk)
for the flat roster. For width `w`, subtract the `k` largest eligible
balances from the sum and divide what remains by `w - k`, rounding down.
Take the minimum for `0 <= k < w`. Each stripe needs at least `w - k`
distinct targets outside any `k` members. For erasure coding, multiply
the resulting **shard** credit by the data width only after division.
[`FlatCredit.capacity`](../proofs/local-root/TargetBatch.v) proves that
this minimum matches the equal-slot supply test on a flat roster.

Keep the minimum when all members are required, the sum for one copy
and one maximum for two. For wider choices keep only the `w - 1` largest
balances in the existing member walk. This costs `O(D w)` comparisons
for `D` members and at most 63 counters, with no second read or persistent
index. Do not mix balances across revisions. Reject an answer above the
bound on any reporting path, a successful impossible grant, or refusal
of the same request on a balanced control with enough space. Retest
after a clean export and an owner kill. These are checks on admission,
not evidence of safe turnover or faster writes.

**A reservation must remain spendable.** On `0c2830283`, a [160 MiB grant](../validation/local-fuse-quota/README.md#spending-the-reservation)
survived reopen but ran out of space after 67 MiB. Trace the decision from
`begin_range_mutation` through `PoolRuntime::check_unwritten_growth`.
`file_append_floor` prices the logical range with framing and receipts.
`check_payload_capacity` compares the increase against the same available
credit, then `check_data_claim_admission` checks width and the low-water
mark. Neither aggregate test establishes a feasible second copy for the
whole range.

Reject an impossible grant before changing extents, size or accounting.
For grants that pass the bound, require a [funded conversion plan](design/pool-writeback-and-reuse.md#keep-every-accepted-write-payable)
for the remaining ranges. Deduct required receipt copies and publication
workspace on the members that owe them. A logical price averaged across
targets is not a debit on those members. Persist enough information to
restore the claim before admitting sibling writes on import. Converting a
range consumes its own funding, not fresh free space. Retain the old claim
until selection replaces it. If an existing grant cannot be backed on
reopen, report the deficit and stop competing allocations. Do not silently
shrink the file or report the unpaid range as available.

**One exact case.** Start with the same eligible disks for every new unit.
Use equal, interchangeable slots after charging existing claims and funding
the [whole publication](design/pool-writeback-and-reuse.md#keep-every-accepted-write-payable).
Each mirror needs two distinct disks. If separation is by site instead,
sum slots per site first, but only when any slot there is interchangeable
and each disk belongs to just one site. Let `T` be the total and `L` the
largest disk or site balance (zero for an empty roster). A batch of `s`
single-copy units and `m` mirrored units fits exactly when:

```text
s + 2m <= T       all copies fit
m <= T - L        each mirror can put a copy outside the largest domain
```

For `8, 1, 1`, the single-copy filesystem alone can use ten units. The
mirrored volume alone can use two, not five. Together they can use six
and two respectively, not seven and two. Those individual ceilings are
alternatives, not reservations. Once a grant takes one small disk's last
slot, the second mirror no longer fits. Recompute from the actual debit,
not from a hypothetical rearrangement of accepted writes.

[`MixedSpace.joint_limit`](../proofs/local-root/TargetBatch.v) proves both
directions for these slot balances. At each domain, start as many remaining
pairs as fit, then fill spare slots with singles. In subsequent domains
the missing halves of those pairs now count as singles. An independent
search assigned each pair to two different disks and each single to one.
For four disks with 0–4 slots each, 0–17 singles and 0–9 pairs, it agreed
in all 112,500 cases. Of these, 16,709 fit. The total alone admitted 88
more. This checks neither the price of a slot nor real device behavior.

**Compute once per eligible set, not per mount.** For a few domains scan
the balances once, keeping a checked sum and maximum. For frequent queries
on large rosters, [update the existing index](#refresh-only-the-paths-a-debit-changes)
with `(sum, max)` at each branch. A balanced tree takes `O(log D)` work per
changed domain and `O(1)` to read the pair for `D` domains. Group by exact
eligibility, separation rule and slot class, not by dataset name. Bound
the number of cached groups. Include the cost of updating every affected
group. Fall back to the scan if maintenance costs more. A change in epoch,
eligibility or grants invalidates stale results. Use the [batch planner](#place-several-datasets-against-the-same-free-slots)
for different eligibility and [actual ranges](#when-a-count-cannot-decide)
for unequal charges. Do not divide raw free bytes into imaginary slots.

**Report one view through each carrier.** The Pool owner supplies the
physical balances and the projection for each binding. Keep common metadata
and replay reserves out of all free balances. Account for each outstanding
grant once. A failed capacity query is unknown, not zero or permission to
reuse stale credit. Preserve the [status error](../README.md) and fail a
`statfs` query that cannot establish its input.

- For FUSE and dataset listing, cap new logical space by the dataset's
  placement, then apply quota and caller reserves. Round down to whole
  blocks. Keep `bavail <= bfree <= blocks`. A measured value is not a
  guarantee that an arbitrary future write fits.
- For ublk, keep the selected volume length and sector size. Less room for
  new allocations does not resize a live disk. Report allocation headroom
  separately from geometry and from free space inside a guest filesystem.
- Recheck actual placements and acquire grants at admission. A zero balance
  for new work cannot revoke an accepted write's funding. A missing required
  site, an exhausted quota and a full member need distinct explanations.

### Price the batch before counting slots

Two Pools have `10, 6, 6` and `10, 5, 7` bytes free. Both have 22 bytes,
the same largest disk and four whole four-byte slots. Charge two bytes
per disk for receipts. The first Pool still has `2, 1, 1` slots and can
take two mirror pairs. The second has `2, 0, 1` and cannot. A fourth
member that only needs a generation marker can stop **either** batch
if the marker does not fit.

At `0ecb09dac`, [PoolRuntime](../crates/tidefs-pool-runtime/src/lib.rs)
uses `file_append_floor` to price a grant. The [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
includes receipt copies in `data_object_append_cost` but returns one
number. Keep the per-member distinction that `batch_member_credit`
already makes for actual appends. For each proposed batch:

1. Start with each member's spendable bytes `B` after protecting older
   claims and recovery. When converting a grant, transfer only its own
   funding into this decision. Include the unpaid remainder in the plan.
2. Price the work independent of target choice on **each** member as `C`.
   Count [new receipts](#check-repeated-keys-before-reserving-receipt-generations)
   on every required authority, even those getting no payload. If the last
   generation exceeds the reserved range, include the extension on every
   member it must reach, including those outside the I/O class. Include
   the other [publication costs](design/pool-writeback-and-reuse.md#keep-every-accepted-write-payable)
   once. Check `B >= C` everywhere. Clamping a deficit to zero slots
   would let another disk hide a failed receipt or marker.
3. On each eligible disk with interchangeable, jointly usable parts of
   framed price `P > 0`, use `floor((B - C) / P)` slots. Apply the
   [nested count](#plan-equal-units-across-nodes-and-sites) or the
   [pair rule](#how-much-space-can-each-dataset-use). Reprice `C` for
   each probe. Binary search requires that removing units cannot raise
   any member's common cost at fixed prices and eligibility. Use actual
   range planning if placement changes the price. A conservative bound
   can fund a plan but cannot prove shortage.

**Frequent single-copy and mirror queries.** Scan small rosters. For a
large flat set of `D` eligible disks with identical `P` and the same `C`
on each, keep the minimum and maximum budget, sum `Q` of `floor(B / P)`
and a multiset of `B mod P`. Once the common costs fit, compute:

```text
T = Q - D × floor(C / P) - count of remainders strictly below (C mod P)
L = floor((max B - C) / P)
```

Each disk below the threshold loses one more slot. Check members outside
this set separately. The shortcut does not remove any required remote
writes. Use the [query and update mix](#when-to-index-mirror-capacity)
to decide whether to maintain these counts.

[`ByteQuote.exact`, `smaller` and `pair_quote`](../proofs/local-root/TargetBatch.v)
check the byte test, prefix search and remainder calculation. Independent
enumeration matched all 395,460 cases: three budgets 0–12, prices 2–4,
0–3 singles and 0–3 pairs excluding an empty batch, one receipt byte per
unit on each disk, and one marker byte on all four members when the batch
exceeded one or three reserved generations. The fourth had zero or one
byte. Ignoring that member admitted 10,307 impossible batches. Omitting
the remainder count admitted 14,497. These are model prices, not measured
encoder costs.

#### Price a grant before the caller chooses when to sync

**One sync at the end is a poor estimate for a reservation.** In the
[six installed file and volume runs](../validation/local-volume-snapshot-identity/README.md#when-did-the-remaining-chunks-stop-fitting)
on `3e9f6fc58`, each synced MiB added 64 entries to the file's content
manifest. Each new copy contained **all** entries so far. The two framed
copies written at sync `j` cost `2 × (276 + 40 × 64 × j)` bytes. Matching
the copies to their receipts and the following Pool root gave these sums,
excluding the initial empty manifest, receipts and other metadata:

| File prefix synced | Runs | Manifest bytes per run, both copies |
| ---: | ---: | ---: |
| 57 MiB | 1 | 8,494,824 |
| 63 MiB | 2 | 10,356,696 |
| 80 MiB | 3 | 16,632,960 |

At the same [wire size](../crates/tidefs-local-filesystem/src/encoding.rs),
syncing each of the 5,120 whole 16 KiB chunks separately would write
1,051,607,040 manifest bytes alone. That is a projection, not a run or a
claim about peak live bytes. Placement varied: do not split the total
evenly over members.

**Exact case.** Let `s` whole units be complete and `n` interchangeable
first fills remain. Use one fixed policy and eligible tree with no reuse.
Each group of `k > 0` fills pays, on member `d`, `k × U[d]` for work such
as receipts and `F[d,s+k]` for publication. These costs are nonnegative,
independent of target choice and prior grouping. Payload placement costs
extra. A sync without changes appends nothing. Each fill can be synced
separately. Use this common charge in the [batch test](#price-the-batch-before-counting-slots):

```text
C[d,s,n] = n × U[d] + sum of F[d,j] for j = s+1 through s+n
if F[d,j] = A[d] + B[d] × j:
    C[d,s,n] = n × (U[d] + A[d]) + B[d] × n × (2s+n+1) / 2
```

Every grouping pays for a subset of those publication points. Syncing
each fill reaches the bound on **every member at once**. Even an allocator
that knew the caller's schedule would need to cover that case. Conversely,
one [interval assignment](#plan-equal-units-across-nodes-and-sites) after
deducting `C` covers all groupings. With linear prices the calculation
takes constant work per member. Divide an even factor before multiplying
and check for overflow. Do not materialize a row per future sync.

After selecting `k` fills, keep `C[d,s+k,n-k]` and the unspent payload
assignments. Release only the charges for skipped publication points,
after accounting for [both outcomes](design/pool-writeback-and-reuse.md#budget-the-losing-outcome-too).
Recover progress from the selected root, not the last submitted write.
The dataset supplies the edit costs. The shared Pool owner protects them
against file and volume writers alike. Neither carrier predicts syncs.

For movable metadata like the observed manifests, fund actual placements
or use safe per-member bounds. Bounds can establish safety, not shortage.
If the edit depends on prior splits, partial fills, changing policy or
slot returns, use the [physical plan](design/pool-writeback-and-reuse.md#build-one-physical-plan-from-the-proposed-edit).
When repeated whole-map copies dominate, compare [bounded range edits](design/adaptive-storage.md#metadata-and-logical-ranges)
and funded reuse rather than relying on callers to batch.

[SyncCuts](../proofs/local-root/TargetBatch.v) checks the fixed and
schedule-dependent placement tests, the remaining charge and the linear
formula. Independent enumeration tried every grouping and mirror pair for
one to five units, three payload disks and a fourth member charging only
publication. Across 33,408 synthetic boundary cases, 2,424 passed both
tests. Pricing only one final sync admitted 17,223 additional cases that
failed some grouping. The model does not verify the installed allocator.

#### Put the small syncs last

When a manifest grows with each write, the same number of syncs can cost
much more at the end of a fill than at the start. Use the latest possible
publication points to stress a proposed layout. **Do not impose a sync
limit on the caller.** For an ordinary grant keep the all-singles bound
above unless the implementation can prove a tighter publication bound.

Keep the same cost assumptions and require each member's fee to be
nondecreasing with progress. Suppose `n` whole units will reach storage
in `m` nonempty publications of at most `L` units each, `m <= n <= m × L`.
Number the publications from one. Publication `i` cannot finish more than
`i × L` units or leave fewer than `m - i` units. Fill each batch to the
limit while leaving at least one unit per remaining publication. That
schedule reaches the smaller bound at every step:

```text
x[i] = min(i × L, n - m + i)
```

Publishing at `s + x[i]` maximizes the bill on every member at once.
For a linear price, sum the two arithmetic progressions in constant
work. Let `T(j) = j × (j+1) / 2` and `q = floor((n-m)/(L-1))` for `L > 1`.
Use `q = 0` for `L = 1`. The per-member bill is

```text
rows = m × s + T(m) + (L-1) × T(q) + (m-q) × (n-m)
bill = n × U + m × A + B × rows
```

Count actual publications, including intermediate manifests, not just
`fsync` calls. Use checked arithmetic. [`SyncCuts.latest_fits` and
`latest_bound`](../proofs/local-root/TargetBatch.v) prove the schedule is
legal and maximizes the bill. Enumeration through 13 units and limits
1–16 checked 107,221 schedules against the latest points and the row sum.

#### When to index mirror capacity

**Do not rewrite every entry for a common receipt charge.** Starting at
one verified ledger revision, keep an offset `A` for bytes since debited
equally from every member of this class. Update the stored budgets `B`
for individual debits only. The current balance is `B - A`. In the
[byte test](#price-the-batch-before-counting-slots), substitute `A + C`
for `C`, including in the minimum check. Never apply the offset twice.
If the charge reaches only some members, update those balances separately.
These are disposable views of the Pool ledger, not grants.

A debit of `k × P` on one disk reduces `Q` by `k` and leaves its remainder
unchanged. For mostly whole parts, try a sorted array of remainders with
a separate tree of budget minima and maxima. Search and whole-part updates
cost `O(log D)`. Moving a changed remainder can cost `O(D)`. If that
happens often, compare a scan with a balanced tree keyed by remainder and
disk ID, storing subtree counts and budget extrema. The tree keeps both
operations `O(log D)`. Either index needs `O(D)` extra space per class.

Start with the scan. Use the [shared payback rule](design/adaptive-storage.md#control-the-total-cost-not-one-counter)
over the expected lifetime of this view. Count builds, updates, bytes
moved, queries and retirement. Compare answers on the same ledger revision
before switching. On a missing update, price or roster change, or impending
overflow, discard the view and scan authoritative balances. Restart at
`A = 0` only after taking a fresh view. Never resume from an old offset.

**Cost comparison, not a carrier result.** A standalone Rust replay on one
Linux x86-64 vCPU compared a scan with the sorted array. Both used the same
offset and the same synthetic budgets (4–8 GiB per disk). Each step
debited two distinct disks by 16,652 bytes each and all disks by 569
bytes each. A query priced 1–4,096 more such receipts per disk. Each
sample averaged elapsed time per window, including construction, updates,
queries and teardown. The table shows medians. Extra bytes count only
the arrays: one 16-bit remainder per disk and `2D` pairs of 64-bit extrema.

| Disks | Steps | Steps per query | Scan (µs) | Array (µs) | Extra bytes |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 3 | 4,096 | 1 | 74 | 198 | 102 |
| 256 | 4,096 | 1 | 3,968 | 448 | 8,704 |
| 256 | 4,096 | 64 | 75 | 270 | 8,704 |
| 4,096 | 64 | 64 | 11 | 97 | 139,264 |
| 4,096 | 4,096 | 64 | 649 | 395 | 139,264 |

The faster method won all 12 alternating paired samples in each row.
Replacing every fourth pair of payload debits with 4,364-byte parts made
the last comparison inconclusive: the scan won at the median but not in
every pair. Across five roster sizes and both debit patterns, 42,280
probes agreed with direct subtraction on each disk, including minimum
balance boundaries and rebuilds. The replay did not measure the balanced
tree, owner contention, extent allocation or I/O. Do not use these sizes
as promotion thresholds.

### Plan equal units across nodes and sites

Two blocks each need three copies, at most one per node and two per site.
Site A has two disks with two free slots each on **one** node. Site B
has two nodes with one slot each. All six copies appear to fit by disk
and by site. But A can take only two copies, one per block. Move one
of A's disks to a separate node and all six fit without adding space.

Use the [same tree](#exact-case-nested-limits-and-interchangeable-targets)
for `n > 0` new units only when they have the same eligible disks, width
`w > 0`, nested caps and interchangeable parts. Count every physical disk
once. Use the [funded slot balances](#place-several-datasets-against-the-same-free-slots),
not raw bytes. The dataset supplies the limits. The Pool owner computes
one answer for file and volume requests on the same view:

```text
disk supply   = min(free slots, n) if eligible, otherwise 0
branch supply = min(per-unit cap × n, sum of child supplies)
batch fits    = root supply >= w × n
```

**Assign without a graph per unit.** Give the root `w × n` consecutive
positions. At each branch split its interval among children in stable
order. Use the [preferred split](../proofs/local-root/TargetSearch.v)
within the bounds that fit both children. At the leaves map each position
to a distinct funded slot. Cycle through all `n` units in a fixed order
across the entire interval. Never restart at a worker, site or disk.
Two disks taking one slot each for two single-copy units would otherwise
both serve the first unit.

Each unit gets `w` turns. A branch with cap `c` receives at most `c × n`
consecutive positions, so no unit visits it more than `c` times. Keep
the intervals and slot grants until consumed or released. Bind unit order,
policy revisions, topology and grant generation before delegating. A worker
spending out of order must use the original positions. Do not recalculate
the cycle from a shorter queue after a cancellation or restart. Revalidate
the [full plan](#turn-intent-into-a-durable-placement) before issue. The
count alone reserves nothing and never authorizes moving a retained copy.

For `D` tree entries, one bottom-up count and a top-down split take `O(D)`
work and `O(D)` stored counts and intervals. Cache each child result for
the pass. Stream all `w × n` targets in position order or look up one
unit's `w` positions by binary search on the disk interval ends. Do not
walk the tree afresh for each unit as the reference model does.
For a headroom query, use [monotone prices](#price-the-batch-before-counting-slots)
and binary search up to the total slots **before** batch charges divided
by `w`. Each scan costs `O(D)`. Check arithmetic for overflow. Use
the direct walk for one unit and the cheaper [pair rule](#how-much-space-can-each-dataset-use)
where it applies. Use the batch planner for mixed policies. A partial
roster or an expired grant cannot certify shortage.

[`Uniform.necessary` and `Uniform.construct`](../proofs/local-root/TargetBatch.v)
prove both directions against `fits_batch`. Independent enumeration used
five disks with 0–3 slots each, disks 0 and 1 sharing a node, disks 0–2
at A and 3–4 at B, all other nodes distinct. With one copy per node at
most, site caps independently 1–2 and widths and batch sizes 1–4, the
count agreed in all 65,536 cases. Ignoring the shared node admitted 1,041
impossible batches. All 31,547 feasible batches produced legal assignments
when preferring the left child, the right child or an even split. These
checks do not establish slot prices, device performance or recovery.

#### Answer repeated capacity queries without polling every disk

Site A offers eight slots on two disks. Site B offers four on one disk.
Each unit needs three distinct disks, at most two at A. Both sites can
take their share of the first unit. If A's balances are `7, 1`, only one
unit fits. With `4, 4`, four fit. Neither the site totals nor an answer
for one unit tells a remote planner how many units it can promise.

Use the [equal-unit rule](#plan-equal-units-across-nodes-and-sites) on a
fixed set of funded slots. For a maximum width `W`, each subtree can
report just `W` counts `C[0..W-1]`. Entry `k` bounds its contribution to
any batch of `n` units by `k × n + C[k]` slots. A disk can offer either
its whole balance or one slot per unit, whichever is smaller. At a branch
either the cap binds or the two child bounds add:

```text
eligible disk:  C[0] = free slots, all other entries zero
excluded disk:  all entries zero
branch cap c:   C[k] = 0                                      if k >= c
                C[k] = min over 0 <= i <= k of L[i] + R[k-i]  otherwise

largest batch of width w = min over 0 <= k < w of floor(Croot[k] / (w-k))
```

For `1 <= w <= W`, higher terms already allow `w × n` slots. At A and B
combined, the first three counts are `12, 5, 1` versus `12, 8, 4`.
The last count limits the first layout to one unit. For a child split,
take the minimum of the requested count and all `k × n + Cchild[k]` for
`k < w`. This gives the exact usable count up to that request. Keep the
original unit order and interval offsets when delegating the split.
[`CapacityProfile.truncated` and `grant`](../proofs/local-root/TargetBatch.v)
prove the clipped count test and the batch ceiling against `fits_batch`.
In the five-disk enumeration above, all 16,384 ceilings matched exhaustive
placement. Dividing the total by width overstated 8,378 of them.

**Ownership and refresh.** At `84a14a1b0` the [local planner](../crates/tidefs-local-object-store/src/pool/mod.rs)
still takes its width from Pool properties. After dataset policy binding,
let the shared planner cache counts by eligibility, caps and funded slot
class. Nodes supply balances, not placement rules. Pin the same roster,
policy and ledger revision for every child. Merge disjoint children once.
A site can send its counts instead of its disk list per update. It must
still back any assigned interval with exclusive grants. Two carriers
cannot both spend the reported maximum. Recheck the revision and debit
the ledger before issue. Invalidate on a missing update or owner change.
Recover from the ledger, never from cached counts.

For `D` entries and height `h`, cache `O(D × W)` counts. Build bottom up
in `O(D × W²)`, refresh one path in `O(h × W²)` and query in `O(w)`.
Coalesce shared ancestors for simultaneous changes. Use checked arithmetic.
Never reuse the ceiling across batch sizes if the [price](#price-the-batch-before-counting-slots)
changes the balances. Reprice and walk the tree instead. Keep the direct
walk for wide or cold classes, and the simpler pair rule where applicable.
Build a profile only when observed query savings cover construction,
refresh and memory within the [switching budget](design/adaptive-storage.md).
Compare answers at the same revision before switching. Drop the cache on
disagreement or pressure. An incomplete view cannot establish `ENOSPC`.

**Cost check, not carrier throughput.** A standalone Linux x86-64 replay
used four equal sites, two disks per node, one copy per node and at most
two per site. Each window replaced 2,048 individual disk balances with
values in `0..8191`. A fit query checks one batch size. A maximum query
compares the formula with binary search using the full count. Times are
median µs per window including construction, updates and teardown, over
12 alternating pairs on one vCPU with Rust 1.88 `-O` and overflow checks.
The faster method won every pair shown.

| Disks | Width | Query | Updates per query | Walk | Profile |
| ---: | ---: | --- | ---: | ---: | ---: |
| 16 | 6 | Fit | 1 | 54 | 159 |
| 16 | 6 | Maximum | 1 | 534 | 202 |
| 256 | 3 | Fit | 1 | 330 | 120 |
| 256 | 6 | Fit | 1 | 325 | 385 |
| 4,096 | 6 | Fit | 1 | 4,480 | 720 |
| 4,096 | 6 | Fit | 64 | 79 | 679 |
| 4,096 | 6 | Maximum | 64 | 1,531 | 701 |

At 4,096 disks and width six the profile used 192 KiB for counts, folding
each pair of disks into one node balance. Even there the walk won for
infrequent fit queries. These are not promotion thresholds. The replay
excluded grant contention, remote traffic, actual target issue and I/O.

#### Check mixed copy counts against one site profile

A file block needs one copy. Two blocks on a mirrored volume need two
copies each. A block on another volume needs three copies. Three disks
on separate nodes have `5, 2, 1` slots.
The first two share site A, which can take two copies per block. The
third is at B. All eight slots appear usable. Each width fits on its own.
But the two mirrors and the triple need **four** slots outside the first
disk. Only three exist. With `4, 3, 1` slots, put one copy of every block
on the first disk, one of each volume block on the second and the last
copy of the triple on the third.

Use the [site counts](#answer-repeated-capacity-queries-without-polling-every-disk)
when only the widths differ. Require the same eligible disks, nested caps
and interchangeable funded slots. Count all unassigned obligations that
must coexist, not just the current carrier's requests. Exclude slots
already committed to fixed placements. For `W` at least the largest
requested width and `0 <= k < W`, compute:

```text
demand[k] = sum over units i of max(0, width[i] - k)
shortage  = max over k of max(0, demand[k] - Croot[k])
```

`Croot[k]` is the fewest slots on a set of disks whose removal leaves at
most `k` legal targets per unit. Those disks must take at least `demand[k]`
copies. Conversely, for any removed set, take `k` to be the number of
legal targets left. The set costs at least `Croot[k]`. So these `W` tests
give the largest [disk cut deficit](#place-several-datasets-against-the-same-free-slots).
At widths one and two they reduce to the total and outside bounds for
[singles and mirrors](#how-much-space-can-each-dataset-use).

Keep a histogram of widths. Walking down from `W` to one, add each bin
to the running unit count and that count to the running demand. Bin `j`
gives `demand[j-1]`. This takes `O(W)` work and space after counting the
units. If no cut is short and prices stay fixed, the number of additional
units of width `1 <= w <= W` that pass every cut is
`min over k < w of floor((Croot[k] - demand[k]) / (w-k))`. Do not add
the answers for different widths. Recompute after a debit or price change.

On a short cut, follow the minimizing child splits to recover the disks.
Recheck the deficit against the full pinned view before refusing. On
success, still construct and verify a joint assignment before admission.
Use the full planner for different eligibility or caps. A single-copy
dataset restricted to A cannot borrow B's slots. Never apply the common
tree check to a partially placed unit that must avoid a particular disk.

[`MixedWidths.cuts`, `necessary` and `headroom`](../proofs/local-root/TargetBatch.v)
prove equivalence to all disk cut bounds, necessity for every legal plan
and the additional-unit formula. They do not prove the search constructs
a plan. On the [five-disk tree](#plan-equal-units-across-nodes-and-sites),
enumerate all mixed multisets of two to four widths from one to four.
Allow each unit to take any legal subset up to its width and minimize
missing copies. The formula matched all 217,088 cases. Checking total
slots and each width separately missed 1,911 impossible batches. The
43,312 feasible batches also matched all 173,248 additional-width checks.

### Which targets keep the remaining grants payable?

Four disks A–D have `3, 1, 1, 1` slots. A file needs one copy and a
volume needs two mirror pairs. Putting the file on B is safe. Starting
instead with a pair on C and D is safe too. Let both workers act on that same
view and only A has room for the last pair. **Even disjoint writes can
break a reservation.** Put the file on A and the two pairs fit on C,D
and A,B.

Use the [equal-slot case](#how-much-space-can-each-dataset-use) only.
Start from a feasible set of **all** outstanding units, including the
proposed work. The balances include slots held for this set but exclude
fixed placements and other obligations. Let `T` be their sum, `L` their
maximum and `m` the number of mirror pairs still owed **before** the step.
Count each unit once, whether it needs one copy or two.

- **One run.** Propose `n` singles on one domain or `n` pairs on the same
  two distinct domains. Check each target has `n` slots and the request
  owns those units. Let `U` be the largest untouched balance, zero if none.
  The run preserves the remaining claims exactly when `n <= T - m - U`.
  Each chosen balance falls by `n`, so only an untouched domain can
  become too large. Shorten the run or try other targets before issue.
  For one unit, any legal choice works if `T - m > L`. At equality the
  choice must include every domain tied at `L`.
- **Several proposals.** Check the union for duplicate claims, domain
  separation and overlapping slots. For `k` units in total, compute `L'`
  after their combined debits. Require `k + m + L' <= T`. The total-space
  test already holds because each unit removes exactly its own copies
  from the bill and the balances. Validate and charge against one version
  of the grant ledger. Two successful checks on an old view do not compose.
- **Independent workers.** The owner can split `T - m - L` unrestricted
  choices **in total** across workers with disjoint slots and claims.
  This suffices because debits cannot increase `L`. Count the full delegated
  amount against competing work until settlement. Never reuse an allowance
  from a stale or partial view. Use the [grant handoff](design/adaptive-storage.md#hand-off-a-physical-grant)
  for fencing and recovery. No allowance left means rejoin the owner for a
  combined check or use preassigned targets, not `ENOSPC`.

**One member can hold as much as all others combined.** On `8, 1, 1`,
using both small members for the first pair loses the second. For fresh
two-copy Data the [Pool](../crates/tidefs-local-object-store/src/pool/mod.rs)
now puts one copy on the dominant member and one on the most open other
member. It compares spendable tails after reserves, markers and batch
receipts, not device sizes. It ranks by space after framing, breaks ties
by device ID and checks again after each debit. The eligible roster and
receipt format do not change. Exact retries keep their original targets.

This preference requires raw credit for every candidate, device separation
and more candidates than copies. With no dominant tail, keep the ring:
always picking the two largest could concentrate traffic on two disks when
other pairs work. The shortcut scans existing balances without building
a ring or another index. Credit lookups still cost `O(log D)` per candidate.
[`MixedSpace.dominant_mirror`](../proofs/local-root/TargetBatch.v) proves
the step preserves any feasible remainder in the interchangeable-slot model.
It does not price future syncs, different framing costs or pinned ranges.

Keep ranking as a preference inside `plan_pool_wide_placement_with_credit`.
Check the proposed debit before fixing targets. Never redirect a retained
receipt. On a small roster scan once for the three largest `(balance, ID)`
entries, keeping ties. At most two are targets, so each run test takes
constant work. On a large busy roster merge those three entries per branch
of the proposed balance index. Charge `O(log D)` per changed domain, not
per slot. Keep the scan if index updates and retries cost more. Neither
path substitutes for funding real extents and their publication.

[MixedSpace](../proofs/local-root/TargetBatch.v) checks `single_run`,
`mirror_run`, `debit_limit` and `independent_choices`. Explicit placement
search over the 16,709 feasible cases above agreed on all 194,104 nonempty
fixed-target runs within the request and disk limits. Of 139,368 unordered
pairs of individually safe one-unit choices on disjoint domains within the
same demand, 504 failed together. These are model cases, not carrier data.

### When a count cannot decide

- **Different roles.** If parity can go only on A but data fits A or B,
  assigning data to A first can strand parity. For independent role-to-disk
  eligibility with nested caps, use an integral flow: source to one vertex
  per part with unit capacity, eligible edges to disks, then unit disk
  edges up the capped hierarchy to the sink. Require flow equal to the full width. Residual
  paths can move data to B. A short flow on a truncated candidate graph
  is not proof of impossibility.
- **Crossing constraints.** A power feed crossing racks, a correlated loss
  set, or several objects competing for the last append run invalidates the
  simple recurrence. Use counts as upper bounds only when they relax the
  constraints. Try the most restricted remaining part first. Record the
  remaining candidates, tentative debits and undo point per depth. Prune
  only on a proved violation. Validate complete assignments, including
  required unions of losses, metadata and the physical plan. Bound each
  slice by memory, candidates and time. Worst-case search can be exponential.
  Refuse unsupported policy complexity at policy admission, not after
  accepting a write.
- **Partial or stale evidence.** Resume from a bounded cursor on the same
  revision or restart on a new one. An incomplete search or stale remote
  advertisement is neither an allocation nor `ENOSPC`. A remote summary
  may show capacity already delegated to this owner. Otherwise obtain exact
  grants, revalidate the entire plan and bind it to publication. Release
  provisional holds on proven abort. Resolve uncertainty before reusing them.
  Never require another unbounded search to finish an accepted write.

Distinguish a physically full member from an impossible protection rule by
checking structural eligibility separately. Do not infer permanent failure
from missing topology, a transiently fenced device, or exhausted planning
credit. An exact rejection applies only to that view and request shape.

## Change policy without rewriting history

Start with creation only. Refuse edits to populated datasets until the
following transition works through both engines. Report requested, active,
and observed protection separately through `tidefsctl` and runtime state.
Show the blocking constraint, affected views and remaining migration work.

- **Prepare:** persist the target revision and cursor against the active
  root. Keep the old promise. During convergence, new writes must satisfy
  both policies, or quiesce writes before beginning. Refuse if staging,
  recovery, retirement and [outstanding grants](#fund-the-first-write-after-a-mirror-upgrade)
  cannot be funded together. If the plan spends a return from an earlier
  move, [check the order](#order-copies-before-spending-the-last-slot) first.
- **Move:** copy and verify bounded regions. Check exact source generation
  and policy at install. If an overlapping write won, discard the stale
  proposal after terminal I/O and reconsider just that region. A staged copy
  is unreachable until selected. A partially converted graph must retain
  the active guarantee after every crash. An incompatible move needs separate
  private staging, not a period of weaker protection.
- **Activate:** select the new policy and the completely covered live root
  together. After a cut, resume the selected transition or observe its
  completion. Never infer completion from an empty worker queue. Cancellation
  before activation keeps the old promise. Reversing an activated change is
  another protected transition.
- **Retire:** snapshots keep the original binding. A clone can share only
  qualifying immutable references. A stronger clone or restore must copy
  insufficiently protected objects before publication or refuse. Keep prior
  receipts, pins and physical ranges through readers, replay, snapshots,
  clones and outstanding workers. Deduplication must preserve every owner's
  constraints or use separate objects. Recompute the common obligation only
  when the last dependent reference leaves.

### Order copies before spending the last slot

Suppose A has one free slot and B has none. A rebalance must move a file
copy from B to A and a volume copy from A to B. A third copy must leave a
retiring disk for A. All three fit in the end. Evacuate first and neither of the other
copies can start. Move the file first, then the volume, then evacuate.
Each step needs a free destination **before** it releases the old copy.
If the file's old slot stays pinned, even that order fails.

At `a1735a64a` [Pool::prepare_device_removal](../crates/tidefs-local-object-store/src/pool/mod.rs)
fences the departing member and visits current receipts in key order. It
can skip rewriting an unaffected object verified on a survivor. It passes the
current receipt and surviving indices to `put_pool_wide_with_durability`.
It does not plan this exchange. Keep the direct path when all copies can
be staged together. In particular, a pure evacuation cannot spend space
on the fenced disk. Run the following check in the common Pool planner
when a proposed **fixed** assignment depends on intermediate reuse.
Neither the FUSE nor the ublk queue knows which slots both can spend.

**Count only guaranteed returns.** Use independent moves, each spending
one interchangeable physical slot on a particular member and returning
at most one. Check every intermediate placement against active obligations,
including shares and failure domains. Keep the exact occurrence, source
receipt, version and actual destination. Model each move as `s → d`, where
`d` pays and `s` gets the return. For an addition or a nonreusable source,
use a common sink as `s`. This is a counter, never a physical target. The
[pinned upgrade walk](#finish-a-live-upgrade-without-restarting-the-walk)
cannot spend its pinned seed. A queued deletion, an append hole or a
return that needs space from another move also earns **zero** credit.

For `free` use slots reserved for this plan after funding grants, metadata,
replay, failed attempts and [reclaim to a safe stop](design/pool-writeback-and-reuse.md#fund-reclaim-to-the-next-safe-stop).
Start the sink at zero. Use checked counts and keep parallel copies distinct.

1. Compute `final[v] = free[v] + returns[v] − spends[v]`. A negative
   result identifies a shortage at `v`. Otherwise start a breadth-first
   walk at every positive final count, including the sink if positive.
   Follow `s → d`. Assign each reached vertex its distance from these
   starts. Every destination must be reached. Two full disks swapping
   copies pass the count but fail this test, even with an idle third disk.
2. Queue moves by destination. At any destination with free space, take
   moves with `rank[s] >= rank[d]` before those with `rank[s] < rank[d]`.
   The latter send a free slot toward a vertex that can keep it at the
   end. In the example the sink, A and B have ranks 0, 1 and 2. Spending
   A's slot on evacuation first would consume its only way out too soon.
3. Simulate to completion before committing to the plan. At execution
   reserve `d`, copy and verify, select the new reference, then credit a
   real `s` only when the allocator confirms reuse under the same reservation.
   Wait for predecessor retirement, pins and outstanding I/O. If a reader
   can delay release indefinitely, plan without the return. Never let a
   sibling spend a promised slot between these steps.

[MoveOrder.exact and preserve](../proofs/local-root/PolicyUpgrade.v) prove
that a complete order exists exactly when the counts balance and each
destination ending full has a move to a lower rank **in the direction
space travels**. In any successful order its last such spend releases
space that must either stay free or be spent later. Conversely, the queue
rule preserves an exit until the last spend. A nonempty blocked remainder
would have equal spends and returns everywhere, so following those exits
would decrease rank forever. The proof covers serial slot accounting,
not the allocator, publication, crash recovery or concurrent execution.

An independent search tried ready moves recursively, caching equal residual
states. Enumerate multisets of `(s,d)` in lexicographic order, sink last,
including self moves and parallel edges. With three members, zero
to five moves and zero to two free slots per member, the queue agreed on
all 167,076 inputs. With four members, up to four moves and zero or one
slot each, it agreed on all 170,016. Of the 73,937 feasible cases, taking
the first ready pair in input order stranded 9,199. These are model cases,
not observed rates of Pool failures.

**Bound the work.** For a small plan try the existing order against a
private copy of the counters first. If it stalls, start again from the
original counts. With dense local indices, adjacency lists, two queues
per destination and one ready entry per eligible member, construction
and scheduling take `O(moves + touched members)` time and scratch. Charge
ID translation separately. Reuse the receipt walk, not a second fleet
scan. On a small node cap the window before allocating. Across sites,
schedule independent groups in parallel only with disjoint reservations
and compatible publications. Share a plan across workers, not forecasts
of free space from each site. A single circulating slot serializes a chain
even with unlimited workers. Price the copy, barriers and reclaim delay
against staging with more headroom.

Do not treat a truncated window, a failed assignment or a timeout as proof
that the Pool is full. Try other legal targets or fund a temporary copy
and check every step. For unequal frames, coupled stripe moves or returns
that depend on a group checkpoint, quote the full physical sequence or
refuse before prepare. On a stale receipt, lost reservation or uncertain
selection, stop dependent moves. Resolve the selected state under the
writer fence, charge retained copies and rebuild the remaining order from
verified receipts and allocator state. Queue positions confer no recovery
authority. A mandatory resume after a cut must have funding that survives
reopen before the removal intent can be published.

### Keep shared bytes protected after promotion or rollback

**Promotion removes lineage, not storage references.** After a volume
clone is promoted and its source snapshot deleted, the promoted volume
can still read the snapshot's original map. Its next repair must work
without looking up that snapshot, the source's current policy or a name.

At the [policy cutover](design/mixed-dataset-recovery.md#bind-the-policy-once-and-verify-it-at-every-use),
keep the following decisions in the catalog and [Pool runtime](../crates/tidefs-pool-runtime/src/lib.rs):

| Operation | Binding selected with the root |
| --- | --- |
| Snapshot | Retain the captured dataset ID and revision with the immutable graph. A later upgrade of the live dataset cannot change this promise. |
| `create_volume_clone` | Give the clone a fresh ID. Resolve placement under the destination parent as for [ordinary creation](#create-and-inspect-the-same-dataset-online-and-offline), and [retain that exact parent decision through recovery](#bind-a-clone-to-the-destination-parents-placement-decision). The source snapshot ID establishes lineage. Neither the source flags nor the copied sync guarantee chooses placement. Check the inherited map before publishing it. New map nodes and payloads use the clone's binding. |
| `promote_volume_clone` | Keep the clone ID, revision and references. Remove the flag and lineage edge together. Preserve the [catalog's dependent check](../crates/tidefs-dataset-catalog/src/lib.rs) and the active export fence. Source deletion may release only what the remaining graph no longer needs. |
| `restore_volume_snapshot` and [filesystem rollback](../crates/tidefs-local-filesystem/src/lib.rs) | Restore captured data under the live ID and **current** policy, with a new root generation. Check both obligations during an upgrade or refuse until it ends. Retaining the source map alone cannot justify publishing only a new root. Preserve the active export and writeback-cache refusals. |

This does not turn a filesystem snapshot-table clone into an independent
writable filesystem. Keep that creation refusal. In every supported case,
select the destination root and its dependencies together. A lost reply
requires checking the selected identity and predecessor before retrying.

**When can the destination share a subtree?** Start with this sufficient
rule. Pin the immutable birth scope, policy definition and receipt authority
for as long as any selected edge requires them. Repair must continue to
meet that birth policy. Within one authenticated roster, each destination
loss case must fit inside **one** case the birth policy covers. Include
the no-loss case. Never combine independent disk failures to claim site
coverage. Also check actual placement, full width, eligible devices, key
access, common metadata and the [complete recovery route](#check-one-recovery-route-end-to-end).
If the test fails, copy under a distinct destination key and verify before
selection, or refuse. Never broaden the source receipt in place.

For example, two copies on different sites today do not let a disk-only
snapshot seed a site-protected clone by reference. A future repair could
legally move both copies to different disks at one site. In the reverse
direction a disk-protected clone may share a qualifying site-protected
subtree. Deleting the source does not permit a cheaper repair of that
subtree. A private overwrite can replace the affected path instead.

[CloneProtection.v](../proofs/local-root/CloneProtection.v) proves that any
repair on the fixed roster preserving the birth loss cases also preserves
the covered destination cases. The check composes across two such edges.
It proves shard survival, not discovery, reference lifetime or repair I/O.
Invalidate the comparison on topology change. Do not follow an unbounded
chain of clone names: use authenticated subtree summaries by birth class.
Bound the number of classes. If the summary is incomplete, walk pinned
dependencies within budget or refuse.
Price any copies, new parent paths and temporary retention of the old view
before starting. Release no shared ranges on an uncertain publication.

#### Count policy references where paths meet

On the [mounted mirror](../validation/local-volume-snapshot-identity/README.md#follow-the-shared-volume-map-through-an-overwrite),
three different volume roots named one map. Two of those roots had equal
bytes but different keys and receipts. At `71309142a`, the [retirement
walk](../crates/tidefs-pool-runtime/src/volume_retirement.rs) checks the
digest on a repeated metadata key and skips the second descent. That
works for collecting keys. It cannot tell repair which dataset policies
still apply to the page below that map.

**Design target.** Keep physical lifetime and protection separate. Pool
Runtime starts with the selected views and pins. Each engine supplies the
authenticated outgoing slots for its own immutable objects. Pool counts
incoming slots by exact birth and protection class. A class identifies a
pinned set of requirements, not a copy count or a comparison on today's
roster. Preserve the binding from each view to its policy revision even
when several views have identical requirements.

For one class, count direct roots and pins at each object. Add one for
each incoming slot whose parent has a positive count for that class.
Count two different slots twice, but never multiply a slot by the number
of paths to its parent. In the observed graph, considering only the three
named views under one class, the old map goes from three to two after the
source overwrite. The leaf and page stay at one. If the clone alone adds
a second class, that class must reach the leaf and page too, even though
the map is already live. Check admission for the new class first.

1. Pin both graphs. Treat a replacement as a new birth, not edits to
   the old object's slots. Combine all additions and drops at a birth
   before propagating, parents before children. For each class, send
   one addition per outgoing slot on zero to positive, one drop on
   positive to zero and nothing otherwise. Never expose a temporary zero
   between two parents' edits. Reject cycles, conflicting references,
   missing inputs and arithmetic overflow or underflow.
2. Select the counts with the changed references. On an uncertain result
   retain both sets of requirements until reconciliation. Rebuild missing
   counts from pinned roots before permitting a weaker repair. Keep birth
   requirements while the object is shared. Zero for one class never
   frees a slot. Follow the [separate release rules](design/foreground-storage-redesign.md#release-detached-page-edges-in-bounded-owner-turns).
3. Use a short inline list for a few classes. When it no longer fits,
   compare paged counts keyed by birth and class with rebuilding from a
   bounded walk. Batch deltas by rank and key; no persistent reverse map
   is needed to follow a parent's outgoing slots. Charge the changed
   counters, slots traversed, sorting, index paths and retained pins.
   A same-class clone can stop at an already covered map. The first or
   last user of a class can touch the entire subtree. If that exceeds
   admission credit, stage and verify a bounded migration before switching
   or refuse the new share. Do not lose an old requirement to save RAM.

[Supports.present_iff and update_iff](../proofs/local-root/CloneProtection.v)
check that positive counts mean reachability and that the deltas reproduce
the defining counts. They assume complete roots and edges, exact old
counts and immutable identities. Reachability needs an acyclic graph.
An independent full walk matched 1,235,200 transitions: all before/after
root subsets on four ordered vertices with zero to two slots per forward
pair and five with zero or one. These are model checks, not Rust or
crash tests. Compare per-class results to a full walk after every cut.
Reject a shortcut that hides work in import or locks every node for a
local share.

#### Compare single-domain losses in one pass

When each policy covers the loss of any one domain at its own level,
check that **each destination domain fits inside one birth domain**.
For example, a birth policy covering one site loss covers one rack loss
if every rack lies within a site. Do not decide by comparing level names.

The Pool needs a complete, [verified mapping](#bind-every-selected-key-to-one-physical-member)
at both levels on the same roster. Include members not currently holding
the object: a repair may use them. For each member, look up its destination
domain in an initially empty table. Record the member's birth domain on
the first visit. A different birth domain on any later visit disproves
containment. Accept only after visiting the whole roster. This checks
loss cases alone, not whether the placement meets the other requirements
above. Missing or ambiguous membership cannot establish containment.

- On a small Pool, use an inline table of exact pairs. With `m` members
  and `d` destination domains, a linear lookup costs at most `m × d`
  comparisons. A singleton needs no allocation.
- For a large Pool, use the topology's checked dense destination ordinals
  and one optional birth ID per ordinal. The pass costs `O(m + d)` time
  including initialization and `O(d)` scratch. Never size by the largest
  external ID. Without dense ordinals, a bounded ordered map costs
  `O(m log(d + 1))` time. Charge scratch before switching. Reuse the
  result by exact policy pair and topology, not per clone or per block.
- For overlapping domains or combined failures, use the general test:
  for each destination loss find one covering birth loss. With `b` birth
  and `r` requested masks this costs at most `b × r × m` member comparisons.
  Do not expand unbounded combinations. If neither check fits, copy under
  a verified destination plan or refuse. Never accept a partial scan.

`one_pass_exact` in [CloneProtection.v](../proofs/local-root/CloneProtection.v)
proves equality with the general test for two total partitions, including
the no-loss case. It models exact table operations, not their cost. The
counterexample puts two racks in one site. Using the rack ID as the site
ID would accept a share that fails the actual test.

#### Keep existing shares safe when the roster grows

**An addition can leave every byte safe but change which repairs are safe.**
Start with disk 0 at site A, 2 at B and 3 at C. A mirror on 0 and 2
promises one disk loss. On this roster that covers one site loss, so a
clone requiring site protection can share it if the other checks pass.
Add disk 1 at A. The old copies still span sites. Moving the copy on 2
to 1 would meet the birth policy and strand the clone on loss of A.

Keep the [per-subtree counts](#protect-what-makes-the-data-reachable) for
**every** dependent policy revision, even when its loss cases add no work
today. Never persist just the reduced set. Promotion or deletion of the
source snapshot cannot erase the clone's requirement.

1. **Unmoved data.** For a pure addition with unchanged old identities,
   domain membership and placements, a single-domain loss removes either
   an old domain or no old targets. Reuse that survival result without a
   payload walk. Still check selection, access, capacity commitments and
   the recovery route. A replacement, changed domain or combined loss
   needs a fresh check of the affected dependencies before a planned change.
2. **Moves.** On the projected roster, expand the pinned birth policy and
   every retained requirement on the shared dependency. Check the proposed
   final locations, **excluding** the copy to retire, against the birth
   cases plus each required loss not contained in a single birth case.
   Above, the only extra case is `{0,1}`. Moving 2 to 3 passes this check;
   moving 2 to 1 fails. Apply the same rule to repair, spare activation,
   evacuation and balancing. New shares still require admission.
3. **Selection and reopen.** At `1ad2b90fc`, [Pool `add_device`](../crates/tidefs-local-object-store/src/pool/mod.rs)
   bumps the placement epoch and refreshes labels and receipt authority.
   For mixed protection, fence old work before exposing new targets. Check
   the topology, selected reference counts, source receipt and predecessor
   again at installation. After restart derive the checks from selected
   bindings before allowing moves. A stale plan cannot retire the source.

For single-domain policies, mark each conflicting destination domain in
the [same scan](#compare-single-domain-losses-in-one-pass) instead of
stopping at the first mismatch. Cache by policy pair and topology. When
scratch is scarce, check all required cases directly within budget. If
the obligations are incomplete or checking exceeds the bound, refuse the
move. Do not copy every clone just to admit an unused disk.

[CloneProtection.v](../proofs/local-root/CloneProtection.v) proves survival
for unchanged paths after addition (`unchanged_after_add`) and equivalence
of the reduced repair check to checking all cases (`exact_repair_check`).
The latter assumes all candidate locations are on the projected roster.
Neither proof establishes reference accounting or crash-safe selection.

### Fund the first write after a mirror upgrade

An unwritten range has no data receipt for the upgrade walk to find.
Switching from one copy to two leaves its logical size unchanged but can
double the payload space owed on first write. At `e2fc367cb`, the
[Pool owner](../crates/tidefs-pool-runtime/src/lib.rs) uses growth in
`file_reservations.total` to trigger an admission check and prices the
aggregate in `volume_write_file_floor`. Neither distinguishes two datasets
with the same number of unwritten bytes and different protection.

**Reprice before prepare.** Keep the grant's dataset ID, remaining range
shape and policy revision with the selected root. The Pool owner must fund
the new obligation even when the byte delta is zero. Include dirty siblings,
[pending volume writes](../crates/tidefs-pool-runtime/src/pending_payload.rs),
the migration itself and [all permitted sync boundaries](#price-a-grant-before-the-caller-chooses-when-to-sync).
Drain old writers or account for their fixed targets. A single stronger
hold can cover both outcomes only if it can pay either one and they cannot
both spend it. Keep separate charges for work that can coexist or strand
space. Never take the difference out of another writer's grant.

**Equal slots on distinct domains.** After charging the other costs, let
`c[i]` be slots available to this joint plan on domain `i`. Let `a[i]`
count first copies fixed there that still need a second copy elsewhere.
Exclude their occupied or committed slots from `c[i]`. If the new binding
cannot retain a verified first copy, price a fresh pair and keep the original
pinned separately. A second copy must be free to use any other domain.
Let `s` and `m` count units with no fixed targets needing one and two copies
respectively, across all participants. Count each unit once.

```text
T = sum c[i]      A = sum a[i]      H = max (c[i] + a[i])
s + 2m + A <= T                     all missing copies fit
m + H <= T                          enough slots outside every domain
```

Each unplaced pair and each first copy fixed on `i` needs a slot outside `i`.
These bounds suffice together. For example, with `c = (4,2,1)`, `s = 1`
and `m = 1`, putting all three first copies on the first disk leaves only
three slots outside it for four required copies. With `a = (2,1,0)` the
same free space suffices. Put the missing copies on disks 2, 2 and 1,
the pair on 1 and 3, and the single on 1.

- **Upgrade** `k` of the `s` single-copy units on an already feasible view.
  With unchanged slot prices and eligibility, require
  `k <= min(T - s - 2m - A, T - m - H)`. Replace `k` singles with `k`
  pairs together. Do not partially activate a dataset. If prices change,
  recompute the full plan with the new [member charges](#price-the-batch-before-counting-slots).
- **Place** missing copies before the remaining [flexible batch](#how-much-space-can-each-dataset-use).
  For a first copy on `i`, choose a different domain `j` with free slots and
  largest `c[j] + a[j]`. A run of `n` from `i` to `j` can use at most
  `min(a[i], c[j], T - m - U)`, where `U` is the maximum `c + a` on
  untouched domains, zero if none. Reduce `a[i]` and `c[j]` together.
  Check concurrent proposals as one debit. Scan small rosters. For busy
  ones, keep the top three sums with IDs and the best two nonempty targets
  in the [balance index](#which-targets-keep-the-remaining-grants-payable).
  Each run changes two paths, `O(log D)` for `D` domains in a balanced
  tree. Use the [general planner](#when-a-count-cannot-decide) if eligibility
  or cost differs. Never infer a disk's exact grants from a site total.

Select the transition and its funded grants together. On each spend,
recheck the selected revision, roster and remaining holds. After a cut,
recover the selected obligations before reopening either writer. At
activation require both a complete walk and funding for the remaining
grants. A space refusal must leave the old policy and grants usable.

[`MirrorUpgrade.exact`, `headroom` and `mate_run`](../proofs/local-root/TargetBatch.v)
check the slot bounds, not physical credit or recovery. An independent
search tried three disks with 0–4 free slots and 0–3 fixed first copies
each, and `s,m` each 0–4. All 200,000 cases agreed. Of these, 36,596 fit.
Treating missing replicas as unrestricted singles admitted 1,506 more.
Of 212,118 candidate runs within the source and destination counts on
feasible views, 6,954 would break another obligation.

### Finish a live upgrade without restarting the walk

For the first one-copy to two-copy trial, pin the exact live root at prepare.
Walk its immutable dependencies in a deterministic order, including maps,
receipts and replay. Persist a bounded traversal cursor under the selected
transition, not a second list of every block. Bind the walk to the dataset,
source root, target revision and topology. Drain prior writers or prove that
their pending installs obey the transition. Charge the pinned graph and
the peak overlap. If that cannot fit, refuse before starting.

The cursor separates old references already settled from those still to
check. Enforce two rules at the common publication boundary:

1. A live edit may keep an exact current reference or remove it. Any new
   reference must satisfy both policies, even if it reuses old bytes through
   a clone, replay or deduplication. Reattaching an old snapshot reference
   behind the cursor counts as new. Do not equate references by digest alone.
2. Advance only after checking that the exact occurrence now meets the target
   or no longer belongs to the live view. Use a stable logical key and
   version, not a physical page slot. Replacing a parent does not establish
   that its children disappeared. When a map splits, prove that all retained
   slices remain tracked or qualify them as new. Select the cursor with the
   changed root or later against its verified successor, never ahead of it.

Suppose a snapshot holds block `x` and a worker copies `x` while the writer
replaces it with `y`. Reject the stale install. Check `y` under both policies.
The live walk can now pass `x`; the snapshot still owns its old copy. Restoring
`x` without qualifying it would make an empty cursor lie about coverage.

[PolicyUpgrade.v](../proofs/local-root/PolicyUpgrade.v) proves that every
unqualified live occurrence stays in the unvisited suffix across arbitrary
such edits. At the end, the live view and retained views satisfy their own
loss cases **provided** common dependencies cover the target and retained
views remain protected. The proof assumes complete enumeration, stable
reference identity, correct admission checks and fixed failure domains.
It does not prove a disk cursor or worker progress. Stop on lost evidence or
topology change. Recheck shared coverage and physical health before selecting
activation. Until that selection, report the old policy as active, even at
zero remaining entries. Report snapshot protection and reclaim separately.

A topology change is not a policy edit. Check the projected loss envelope
for planned evacuation, rebuild, and rebalancing before removing the old
target. On actual loss, report diminished protection, preserve the original
requirement, and block new writes that cannot meet it. Rebuilding does not
make partial protection the new default.

Implement the cutover under the [unreleased authority rule](UNRELEASED_AUTHORITY_POLICY.md#core-rule).
Change writers, readers, recovery, native and guest consumers, tests and
fixtures together. Remove replaced Pool data-policy decisions. Retain the
separate bootstrap and physical roster checks. Do not add a format version,
a second reader, or a new storage mode. Take work from the
[product backlog](PRODUCT_BACKLOG.md#delivery-order).
