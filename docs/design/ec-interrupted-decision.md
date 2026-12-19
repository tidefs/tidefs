# Interrupted canonical decisions on a partial `4+2` roster

Keep the current degraded-import refusal. A narrowly scoped decision rule
can agree with full-roster recovery, but the existing selector reader
does not supply all of its evidence. In particular, a valid witness for
an older decision is not proof that its root is still current.

## Decision and acknowledgment

The [hidden-choice fixture](../../validation/performance/hosted-singleton/EC-HIDDEN-CHOICE.md)
found two cuts with identical four-member observations. Before any
activation, the full roster recovered the predecessor. After one
activation on an omitted member, it recovered the successor. Counting
surviving shards or prepared receipts cannot resolve that difference.

The [Rocq model](../../proofs/local-root/EcInterruptedDecision.v) considers
one publication from an independently established tip. It keeps two
conditions separate:

1. Before issuing the first decision write, seal and verify an exact
   pending marker on **every** member alongside the exact prepare. Once
   the first decision can exist, a member may expose that pending marker,
   the exact decision, or unknown evidence, but it must not appear clear
   of the attempt. A torn or unreadable slot is unknown, not clear.
2. The first valid decision record is the cut for both full and partial
   recovery. A partial roster may use that record for the exact attempt.
   If it has no decision, it may use the predecessor only if its admitted
   members prove a clean negative observation. If it sees pending or
   unknown evidence instead, it refuses. A full roster can also keep the
   predecessor if all members are exactly observed with no decision.

| Observation within the exact attempt | Full roster | Partial roster |
| --- | --- | --- |
| Exact decision | Successor | Successor |
| Only exact clean observations, verified predecessor | Predecessor | Predecessor |
| Pending, no exact decision, and all members exactly observed | Predecessor | Refuse if pending is visible |
| Decision may have been lost, with pending or unreadable evidence and no exact decision | Refuse if the full view is not exact | Refuse |

These are authority choices, not permission to serve missing data. The
importer would still need to authenticate the selected root, references,
keys, member frontiers and the required payloads. A refused attempt can
be resolved with more evidence; it must not trigger automatic repair or
writable operation on the subset.

A decision on one member is an interrupted publication, not an
acknowledgment of tolerance for two omissions. The decision component of
that acknowledgment needs three distinct verified copies; loss of a
copy to unreadability counts against the same budget as omission. This
is not an acknowledgment rule for the entire Pool: data, metadata,
selection and required barriers must all meet the requested floor. If
the declared losses are correlated, check the exact copy assignment
against those losses, not a count of copies alone.

## Keep the existing barrier sequence unless the mapping is exact

`seal_canonical_roster_prepare` already seals and verifies the prepare
on every member before `select_canonical_roster_receipt` activates the
first. Its exact durable prepare and parent link could carry the pending
marker. The current selectors could carry the positive decision if the
cold reader can verify which selector evidence produced it. This would
add no independent witness-write barrier. It would also keep healthy
data reads and parity work unchanged. A second log or another barrier
per checkpoint would add cost to every healthy writer for a cold loss
case; do not adopt one as a fallback.

The mapping is not verified. The current member reader can choose one
valid normal slot when its mate is unreadable, and its third local
witness has its own recovery rule. A normal predecessor read does not
certify the absence of an activation. The [Linux torn-selector fixture](../../validation/performance/hosted-singleton/EC-TORN-CHOICE.md)
retained the exact older local choice next to a newer witness and torn
normal copy. The full roster found the successor and the all-slot check
rejected the torn state. The existing prepared-receipt
check finds an exact linked tail; a missing tail does not prove that no
attempt occurred, particularly if records could be retired or a selector
could be repaired from older evidence. Never turn either result into a
clean negative observation.

Successive publications are a separate gate. A proof must bind the Pool,
roster and epoch, exact parent and successor, and the current attempt.
Checking the tuple on an old decision record is not enough: the reader
must also rule out a newer, possibly interrupted attempt through the
surviving durable evidence. Retain the guards and decisions until that
property survives reclaim and reuse. An old binary or mixed format must
not accept a conflicting choice. The model assumes exact attempt scope,
no rollback to stale media, and one writer; it does not prove those
implementation properties or a multi-publication protocol.

Do not change the selector format or admit a degraded open based on this
model. The two raw fixtures cover an omitted activation and a torn
selector beside an exact predecessor. Neither shows that an implementation
can establish the current attempt after prepare retirement or reuse. Before
changing import, resolve that lifetime, then compare full and partial
recovery on raw block members with the certified failure sets. Account
for selector reads, writes and barriers as well as root availability. If
the existing append and selector barriers cannot establish the same
choice for both readers, retain refusal rather than add a healthy-path
barrier by default.


## Clean mounted export with one member absent

This is a narrower read path, not interrupted-decision recovery. After all
carriers drain and the mounted filesystem closes, the Pool checks the strict
current canonical receipt on the original raw 2+1 roster, fences that live
Pool against further mutations, and seals the same root on each retained
member. Each witness binds the ordered roster, placement epoch, exact root
receipt, current receipt-generation ceiling, and that member's settled raw
span and receipt selection, next birth, and zero stop. Export labels alone
cannot create a witness. One write and durability barrier per member occur
at close, not on ordinary commits.

An explicit mounted read-only open checks that both survivors name the same
exported cut. Each survivor must still have its settled exact selectors and
raw frontier. It may reconstruct only the shard named by the absent roster
slot, verifies both present shards and both receipt copies, then checks the
logical payload and reconstructed shard against the receipt. This does not
open a writable, rebuild, pack, or volume path. Mounted scrub reports the
omission instead of treating reconstruction as full protection.

`EcInterruptedDecision.DrainedExport.no_hidden_successor` models why stale
witnesses cannot authorize a root if a later decision required a larger
ceiling on every member. A later writable Pool open starts above the durable
reservation and must publish and verify that larger ceiling before allocating
a new canonical receipt. The model assumes an exact observation cannot roll
back a durable advance to an earlier one. The concrete reader requires exact
selectors, receipt, marker, span and append stop; it does not certify
arbitrary media rollback, missing writes reported durable, or a foreign
writer that bypasses TideFS receipt authority. Loop tests check the carrier,
not physical media power loss.
