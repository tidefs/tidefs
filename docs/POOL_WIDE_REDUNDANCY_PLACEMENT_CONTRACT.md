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

At creation, take an explicit value or **copy** the nearest configured
ancestor's effective value. For the root, use the create request or the
explicitly reported default of one copy. Persist the resolved value and its
origin with the dataset, not just an instruction to walk today's parent
paths. Use the same rule for offline and live creation. Changing a parent,
renaming, remounting or moving a writer never silently changes existing
children. A malformed or unresolved policy is an error, not a default.
The ordinary property resolver may discard inherited entries on serialization;
use a materialized value for this field. Pool creation can seed the root;
remove the independent Pool data-policy override at cutover.

`PoolRuntime` binds the selected catalog entry, Pool identity, `DatasetId`,
policy revision, predecessor, topology epoch and writer incarnation at
admission. Resolve once per immutable view. Pass references to that view
through grouped operations, not strings or an extra lookup per block. A
revision changes on a policy edit, not on normal writes. Keep it distinct
from a root generation, receipt generation, placement epoch and writer term.
Check the exact inputs again at publication. Reprice stale work before
accepting it. Drain or fence already accepted work under its original
obligations. Never reinterpret it under a cheaper revision.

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
isolation it cannot deliver.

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
   over the resolved layout and eligible inventory. Filter hard constraints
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

## Change policy without rewriting history

Start with creation only. Refuse edits to populated datasets until the
following transition works through both engines. Report requested, active,
and observed protection separately through `tidefsctl` and runtime state.
Show the blocking constraint, affected views and remaining migration work.

- **Prepare:** persist the target revision and cursor against the active
  root. Keep the old promise. During convergence, new writes must satisfy
  both policies, or quiesce writes before beginning. Refuse if staging,
  recovery and retirement cannot be funded together.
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
