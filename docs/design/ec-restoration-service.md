# Budget service through erasure-coded restoration

Surviving a loss, finding space for the replacements, and restoring
protection by a deadline are three different results. Qualify a deadline
only for a named loss history with a legal, funded assignment and enough
service to **select and verify** the restored protection. A stripe staged
on a spare, a successful decode, and the number of bytes copied are not
completion.

This design does not enable degraded erasure-coded (EC) import, move
shards, or change a repair acknowledgement. The current Pool
[`get_erasure_with_repair_receipt`](../../crates/tidefs-local-object-store/src/pool/mod.rs)
can publish a replacement receipt after reconstructing a damaged object.
The existing missing-member rebuild requires the authenticated survivor of
a two-member mirror. Neither path supplies a timed `4+2` rack-restoration
service. Strict partial-roster refusal stays in force.

## Check the exact history, then price the service

Start with the complete affected work list and the same exact assignment
used for [topology and capacity](foreground-storage-redesign.md#fund-the-whole-repair-before-promising-restoration).
Bind the quote to the selected inventory, member incarnations, exact loss
history, policy and destinations. Check that the selected root, maps, keys
and repair publisher are reachable, not just the data shards. A missing
or stale authority, an unsupported loss history, or an unfinished
inventory scan cannot produce a deadline quote.

For that assignment, price the work the chosen path actually issues:

| Work | What to reserve |
| --- | --- |
| Discover and verify | Loss detection from the declared cut, authority and inventory reads, exact surviving inputs, integrity checks, and any allowed failed probes. |
| Reconstruct and transfer | Read fan-in at the actual survivors, CPU for decode and verify, worker and buffer custody, and every directed link the data crosses. |
| Install and select | Framed destination writes and receipts, required readback and barriers, and service at the existing serialized publisher. Include writes to surviving members if the path rewrites the stripe. |
| Retire | Any durable handoff required to bound outstanding allocations. Charge later reclamation separately; a restored stripe does not imply reusable space or renewed readiness for another loss. |

Sum work where it competes. Different sinks do not imply independent
service: many stripes can read the same survivor, traverse the same
uplink, or wait on the same Pool owner. Charge shared links and queues as
well as each direction and endpoint. Separate decode capacity, RAM,
durable space and provider slots from device service. Spare capacity on
one axis cannot pay for a shortage on another. Carry any remaining charge
or blocking from issued work until terminal collection. Count that work
once; don't add it again as unissued demand. For overlapping losses,
include the unfinished work from the first loss. Taking a maximum is valid
only for mutually exclusive histories.

## Include the dependencies and keep foreground service

A whole-window resource total is necessary but not sufficient. A read,
decode, append and selector wait can be serial. For the first certificate,
use a bounded ordered list of phases: budget each phase under its actual
reserved service, then add their upper time bounds. Within a phase, assume
serialization unless independence and completion ordering are proven.
Include queued and non-preemptible work before the phase can run. An average
or an idle p95 is not a service bound. If a static schedule fails, that
does not prove a pipelined one cannot meet the objective; don't claim it
can until the schedule bounds both shared resources and the dependency path.

Protect control and foreground service using the existing
[directional budget](deferred-service-budget.md). Reserve mandatory repair
explicitly alongside any already acknowledged drain. Stop issuing optional
rebake, fill and tier movement while qualifying those reserves. Check
foreground blocking across the whole path, including consecutive holds on
different queues. If the foreground and repair bounds do not fit together,
report which objective lacks a bound. Do not promise bounded progress
through an unbounded shared barrier or by lowering the existing durability
floor. Established recovery still runs under its current rules.

Use the original declared time boundary on retries. Before reporting a
live bound, check elapsed time plus the cost of the exact unfinished
phases. A topology, authority or material route change invalidates that
bound until the owner revalidates the remaining assignment and service.
Do not reset elapsed time or forgive outstanding work. Only exact selected
and verified replacement lowers the outstanding protection obligation.
If restart loses the original timestamp or the evidence needed to bound
elapsed time, report the deadline as unknown rather than starting it again.
Publish separate observables for readable, restoration in progress,
restored protection, and protection with space ready for a further loss.
Do not infer any of those from a worker completing its step alone.

[EcRestorationService.v](../../proofs/local-root/EcRestorationService.v)
checks the resource gates, serial time bound including elapsed time,
and the separation between staged work and settlement. It assumes complete
costs, actual reserved service and exact selection evidence. It does not
establish any provider bound or verify a Linux repair path.

## Charge a source change to the original repair

The Pool's [erasure reader](../../crates/tidefs-local-object-store/src/pool/mod.rs)
checks shard indices and roles against the selected receipt, then verifies
bodies and the reconstructed digest. A faster route can use a different
set of source shards, but cannot change the selected receipt, relabel a
shard, or relax the required failure set. Bind the source plan to the
exact receipt, surviving member incarnations, shard indices, and directed
links. Require enough distinct verified indices for the codec.
Do not count two copies of the same index as two decode inputs. Keep
the existing checks on reconstructed payload and rebuilt shard digests.

For the first bounded route change, stop issuing reads on the old plan.
Wait for terminal collection of every old read on that stripe before
issuing substitutes, even if cancellation was requested. A timeout or
cancel request does not free buffers or queue slots. Carry forward only
survivor buffers held under the exact same receipt and source identity;
otherwise discard them after collection and charge the reread. Do not
hedge reads on the same stripe in this first path. Independent stripes
can still run on separately funded routes.

Before issuing on the new plan, quote the unfinished work on each shared
resource, including any outstanding work from other stripes. Count
carried work once, plus work the revised plan has not submitted. Include
already spent credit in the current window; neither a route change nor
collection refunds it. Recheck elapsed time from the original loss, any
remaining wait to collect old work, and the complete revised path through
selection. Stop advertising the old deadline as soon as its route fails;
if the revised bound does not fit, report it as unavailable without
changing the existing recovery policy. Do not stop a mandatory repair
merely because it cannot meet a claimed deadline.

On a small host, one bounded set of stripe reads avoids a duplicate buffer
set and competing seeks. At scale, account for shared survivor devices
and uplinks across stripes before issuing independent work. Prefer a
source change only when it improves the bound through verified selection,
not just the read or decode phase. Compare it with the unchanged path
under the same loss and foreground load; this design establishes no
OpenZFS or Ceph advantage.

[EcRestorationService.v](../../proofs/local-root/EcRestorationService.v)
checks that the new demand and outstanding charges fit together and the
original clock still includes any collection wait. On a real carrier,
first hold an old read open while an alternate route looks idle. Verify
that it cannot spend the same shared credit or start a duplicate stripe
read, then validate the exact result after terminal collection and route
reselection. Include a changed receipt as a refusal control. A model
result supplies no provider cancellation or timing guarantee.

## Reuse a rollback input only for the exact destination slot

The current repair decodes through the old receipt, then the ordinary
rewrite prices a placement and captures the prior value of each destination
key. Those are different observations. The
[rollback trial](../../validation/performance/hosted-singleton/EC-REPAIR-SERVICE.md#restore-the-previous-slot-not-the-decoders-view)
showed that a decode miss can mean either a vacant slot or a readable slot
whose bytes disagree with the receipt. Rollback restores the prior value,
not the reconstructed shard and not the decoder's filtered view.

For a first reuse trial, use one plain raw `2+1` stripe under the same
uninterrupted Pool owner. Carry only the already verified survivor buffers,
without cloning or parking them across attempts. After the ordinary planner
chooses a destination, let a survivor buffer stand in for its rollback read
only if the exact member incarnation, shard key and live physical birth still
match the observation. Bind the observation to the exact predecessor receipt
and recheck it before replacement issue. Equal bytes or a matching shard
index on another member are not a match. Keep the existing read for every
uncovered destination, including a rejected decode input; a decode miss
must never synthesize an absent rollback value.

Use the existing capture path if any lookup, authority or custody check
is unavailable. Resolve that before overwriting a shard, not by opening a
fallback after a partial rewrite. Keep receipt rollback, sync, verification
and obsolete-placement handoff unchanged. If retaining survivors exceeds the
existing scratch budget, use the rereads rather than adding an unbounded
cache or making ordinary reads keep more state. The
[private reuse pilot](../../validation/performance/hosted-singleton/EC-REPAIR-SERVICE.md#private-pilot-reuse-only-matching-survivor-buffers)
removed two body rereads without increasing tracked write-phase body
storage. The same full writes, barriers and verification remained. Keep
the released path unchanged. Before adding reuse to a real caller, bound
all scratch through publication and show material benefit under matched
foreground load. Fewer reads alone do not qualify a recovery-time win.

## Validate a bound without adding a repair mode

The [raw `2+1` full-rewrite trace](../../validation/performance/hosted-singleton/EC-REPAIR-SERVICE.md)
measured two reads per survivor, writes to all three targets, and receipt
and reclaim handoff work. Read-only reopen verified the replacement
receipt. Count those costs, not just reconstruction and the missing shard.
Compare the same affected set alone and with fixed
offered foreground work on the same backing bottleneck if the supported
carrier permits it. Use a matched run on independent backing resources to
check the attribution. If the repair path has no concurrent mounted caller,
keep this diagnostic Pool evidence; do not make a new caller to claim
mounted concurrency. Keep the existing mirror rebuild as a separate
carrier and guarantee.

Before qualifying a deadline, exercise a one-short service axis with ample
space, cumulative serial latency that misses despite enough bytes, a delayed
or failed seal, and an exact resume without resetting the clock. Report
foreground p95 and missed offers, time to verified protection, and time to
clear remaining retirement and resource charges. Check root, retained views,
and exact data on fresh reopen. A process cut is not physical rack-loss
or power-loss evidence.

**Is this good enough?** A small host can use fixed shares and a short
serial certificate without new threads or accelerators. It may have no safe
deadline on one busy disk. For large checkpoint workloads, partition the
inventory and prepare independent stripes in bounded batches, but reduce
service demand across the whole loss before granting a bound. In particular,
a thousand local budgets do not fund one shared link or selector. Compare
with OpenZFS or Ceph at the same declared loss, foreground load and restored
protection, through full repair and drain. Do not compare body decode with
another system's completed recovery. Until those gates pass, report a
qualified survival result separately from any restoration target.
