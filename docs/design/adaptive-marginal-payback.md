# Measure adaptive payback against the policy already in use

An optional action must pay for its **incremental** effect. Two actions
that each beat the ordinary route in isolation need not improve it when
run together. They might eliminate the same origin read, displace the
same cache space, or compete for a queue while each still fits its byte
budget. A service debit limits harm; it is not evidence of benefit.

This design extends the [serving payback and freshness rules](foreground-storage-redesign.md#measure-payback-before-changing-the-serving-path).
It changes no cache, grant, scheduler, or durable placement policy. The
[auxiliary-pack trial](../../validation/auxiliary-pack-zvol/README.md#measure-fresh-pack-payback-from-attachment)
and [FUSE payload-retention trial](../../validation/mounted-ram-admission/README.md#isolate-payload-retention)
show why fewer member reads do not suffice. Neither trial measures the
incremental benefit of adding an action alongside another. A
[resident-page comparison](../../validation/mounted-ram-admission/README.md#measure-retention-with-resident-linux-file-pages)
did test the existing FUSE host slot alongside a warm Linux page cache.
Measure demand at the serving boundary: the daemon recorded member reads
in both resident arms, but received no FUSE READ requests.

## Compare the active policy with one change

Use the best eligible cheaper route for the candidate while keeping the
other active actions fixed in both arms. If `A` is already active, compare
`A` with `A + B`, not the ordinary route with `B`. Use the same offered
requests, start conditions, competing work, and guarantees. Count the new
fill, grant, or move and all of the work it displaces. If it changes
shared cache residency, include the affected readers' misses and wait. If
it changes shared service, include the affected writes, control, and repair.
Do not add savings claimed by separate trials against an empty baseline.
If the change replaces `A` rather than adding to it, compare `A` with
`B` and include the cost of withdrawing `A` and draining any overlap.

For example, suppose a clean copy lowers total offered-request wait from
100 to 60 units. A grant might also lower it from 100 to 60 by avoiding
the same work. If adding the grant to the clean copy lowers wait from 60
to 58 and adds five units of cost not already measured, the grant does
not pay back. Check the p95 and durable-drain floors separately even if
the aggregate wait improves. Neither aggregate benefit nor spare credit
waives recall, exact view checks, or Pool selection.

## Bind the comparison to what can change its outcome

Record the candidate, direction, exact source and current policy with
the two observation windows. Add a bounded list of affected demand
cohorts and resource domains. A domain is the actual place where work
competes: for example, a host retention budget, shared device queue, or
link direction. Include a shared uplink or CPU when it can affect the
result. Different Pools, mountpoints, or files do not establish
independence. Include a common set of benefiting reads even if the two
actions use different devices. If the owner cannot establish a complete
bounded list, keep the current route.

Bind each listed entry to its active optional-policy generation. Advance
that generation when an admitted fill, retention policy change, delegation,
move, or their drain changes the comparison conditions for that entry.
Ordinary accesses and cache hits do not advance it; represent that variation
with the declared load and validity limits. An incumbent or budget change
between arms invalidates the comparison if it affects the measured scope.
Missing, saturated, or uncertain state supplies no positive evidence.
The candidate trial itself is charged and compared as the one intentional
change; it is not an incumbent. Include its terminal cleanup in the trial.

At acceptance, check the exact context again with the two-window freshness
and service gates. Consume the windows and mark the new action in flight
in the same admission decision that invalidates conflicting comparisons.
Use one optional evaluation per shared domain in the first version. Across
owners, use the existing bounded resource owner if it can serialize this
check; otherwise don't admit a competing optional action on that domain.
Keep accepted work charged through terminal collection even if its context
is superseded. These generations invalidate evidence, not resource debits.
Do not hold a lock through a trial or add a global lock on each read. A
non-overlapping context need not restart observation if all of its recorded
entries and load limits remain valid. A declined or stale proposal does
not revoke an already authorized hit or release any future work from a grant.

[AdaptiveMarginalPayback.v](../../proofs/local-root/AdaptiveMarginalPayback.v)
uses the existing matched-demand gate to check current context and marginal
payback. It proves that a changed entry invalidates its evidence without
invalidating unrelated entries. The model assumes a complete footprint,
correct local generations, and a valid comparison. It cannot infer shared
queues or prove independence from topology labels.

## Bound the cost of changing direction

Two fresh windows can justify a change just before demand reverses. Limit
the work spent on all attempts, including abandoned ones. Keep this limit
separate from [service reserves](deferred-service-budget.md) and live memory.

Start with optional copies on one host. The owner of the shared copy budget
counts completed foreground bytes once, at the serving boundary. A duplicate
sample, internal retry, speculative read or background copy earns nothing.
File and block workers cannot each spend the same increase. For a fixed
owner epoch, use a cumulative counter and a positive rate `r`:

1. Start empty at the current counter. Add only its advance since the last
   sample, capped at the burst limit. No timer or new window refills it.
2. Before issue, debit `r × work` for an upper bound on copied bytes through
   completion or abort. Reserve the peak live bytes alongside all old pins.
   Combine this with the existing evidence and service checks, all or none.
3. Never refund the work. Release memory only when the exact ticket's final
   user finishes. A timeout, generation change or eviction request is not
   completion. Under pressure discard unused credit and advance the counter
   baseline. Do not lose live charges. After owner loss, fence old work and
   reconcile pins before restarting empty. Refuse on uncertain accounting.

For example, at `r = 4`, serving 16 MiB can fund at most 4 MiB of optional
copies from an empty balance. If the attempt aborts, releasing its memory
does not fund the reverse move. This is an example, not a default ratio.
Zero burst disables optional changes without delaying a required drain.

[AdaptiveSwitchBudget.v](../../proofs/local-root/AdaptiveSwitchBudget.v)
checks that over any interval `r × work + closing balance` cannot exceed
the opening balance plus the counter advance. It also checks the fixed live
limit and that a late duplicate release cannot free a later allocation.
It assumes accurate charges, terminal collection and a single serialized
owner. It does not bound latency or prove the rate is profitable.

## Keep a read trial separate from a durable tier move

Start with one immutable extent and a bounded read-only copy. Serve it
through the existing verified-cache checks, with the selected placement
as the fallback. The trial spends optional copy, service, and capacity
credit but does not change the root, receipts, or required failure set.
It can show whether a different device or route saves foreground wait.
It cannot show that the target can replace a required copy or shard.
When credit runs out or evidence expires, stop issuing new trial work.
Keep issued work charged through terminal collection. Do not
adopt the cache copy as durable placement in the first carrier: its
verification, lifetime, and flush rules differ from those of a Pool
allocation.

A durable move needs its own fresh decision. Compare moving against the
policy already serving the extent, including keeping a successful read
copy. Charge the proposed move for source reads, transforms, destination
writes and verification, selection, and retirement. Count pinned source
space through release, not just through the selecting barrier. Do not
count the same saved read as both cache payback and move payback. If that
comparison cannot establish a benefit for the move, keep the current
placement. A required protection repair does not wait for this comparison.

Require the exact current source and placement policy, destination
failure-domain assignment, and full overlap reservation before issuing
the first durable stage. Include the old source, the staged destination,
and the metadata and service needed to finish or abandon the attempt.
Keep the [foreground, acknowledged drain, and repair reserves](deferred-service-budget.md#set-the-budgets-where-work-competes)
outside that quote. Refresh evidence on a change that affects the
comparison. At selection, recheck the selected predecessor, required
protections, and retained grant. A stale attempt can finish collection but cannot
select a replacement or spend its remaining grant on a reverse move.

Publish only through the existing Pool placement and signed root path.
Verify the destination at the same guarantees before selecting a successor
and its [exact retirement debt](deferred-service-budget.md#select-retirement-debt-with-the-move)
together. Before selection, recovery uses
the old placement. After selection, verify the selected successor; do
not fall back to the old copy to hide a broken successor. Keep the source
charged while any reader, snapshot, recoverable predecessor, or issued
operation can use it. Free it only when ordinary reclaim verifies that
the exact source birth is no longer reachable and its custody has ended.
A selected move and physically reusable space are separate results.

On a cheap host, bypass a move when one extent cannot fit alongside its
old copies and reserves. A route that cannot yield at a bounded extent
boundary is not a candidate for online movement. At wider scale, quote
the shared queues, links, and publisher as well as both endpoints; one
slow barrier can put unrelated checkpoint clients behind the move. Keep
the policy off the per-request path, and let independent resource owners
advance without a Pool-wide movement queue. These rules give the move a
chance to pay at equal guarantees; they do not establish an advantage
over OpenZFS or Ceph.

[AdaptiveTierMove.v](../../proofs/local-root/AdaptiveTierMove.v) checks
separate durable admission and the distinction between selected debt and
released capacity. It assumes verified budget, topology, and reachability
inputs. First validate a paused or failed move before selection, a cut
after selection with an old pin still held, and successful source reuse
only after ordinary reclaim. Use the same offered read and checkpoint
load for the incumbent control and report retained bytes, issued work,
and foreground delay through cleanup. This design does not enable a move.

## Reject the design if the comparison costs more than it saves

Start with a bounded offline comparison of the existing carrier controls.
Select an incumbent and a reversible addition that exercise the same
offered demand and a known shared resource. Run ordinary vs. each alone
as diagnostic arms, then incumbent vs. incumbent plus addition as the
admission comparison. Use the same scheduled offers and include setup,
fallback, and cleanup. Inspect per-class p95, missed offers, full drain,
and total charged wait. Keep exact reads and the current sync guarantees.
Change the incumbent while a sample is outstanding and verify refusal on
that scope. A separately verified independent route is the control for
not discarding all observations. Do not enable a new cache, grant, or
move just to produce a comparison.

Bind a daemon-cache comparison to the share of reads that reach the
daemon. Keep application offers as the denominator for caller wait;
do not count kernel page hits as opportunities to save origin work.
Use existing boundary counters or a diagnostic trace off the serving
path. If the share leaves the declared range, the windows are not
interchangeable, even when the file and request schedule are unchanged.
In the [mounted residency transition](../../validation/mounted-ram-admission/README.md#check-payback-when-linux-page-residency-changes),
the host slot cut member reads and reader p95, but no timed pair improved
both reader and synced-writer p95 in both windows. Neither result alone
justifies widening admission.

**Is this good enough?** On cheap hardware, default to the direct route
and one measured change at a time; don't pay for continuous factorial
trials or add hot-path bookkeeping for an unearned win. On wide systems,
keep evidence with the resource owner and let genuinely independent paths
advance without global serialization. Include common links and checkpoint
traffic so local wins cannot conceal a stalled drain. Compare the chosen
combined policy with matched OpenZFS or Ceph at equal guarantees on the
same offered workload. Better hit rates, a solo win, or an unfinished
trace does not establish parity or scale.
