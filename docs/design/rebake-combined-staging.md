# Seal a fresh signed rebake in one batch

**Status: selected design for a private singleton experiment.** The current
signed rebake still uses two staging seals. Both data barriers were the
largest member syscall in their respective [Linux loop traces](../../validation/performance/hosted-singleton/REBAKE-SEAL-TIMING.md).
Try one ordinary append and one staging barrier for a fresh batch. Keep
root publication and its acknowledgment requirements separate. Do not
turn on mounted dispatch or change the disk format for this experiment.

## Quote without reserving

At source capture, under the Pool owner, bind a private quote to the live
owner and the filesystem replacement attempt. The Pool quotes its next
Data receipt generation for the new chunk, within the current durable
reservation. The quote changes no state: no generation advances, no
space or append cursor is held, and the worker gets no writable handle.
It is not a placement receipt or evidence of durability. Capture does
not require an additional worker turn.

In the existing source-copy job, verify the predecessor and encode the new
chunk as today. Use the quoted generation and the exact encoded chunk
checksum to encode the new layout. Update the authenticated rows, produce
the transaction objects, and sign the typed filesystem root on that same
worker. The worker keeps the source birth evidence and the remaining
attempt credit with the immutable draft. The Runtime derives the typed
root key from its bytes, dataset, kind and generation, as it does today.
Neither the filesystem nor the worker chooses a raw offset or mints a
receipt. Use the private signed acceptance fixture, not a second mounted API.

Put the chunk first in the receipt allocation order. The existing generic
batch sorts absent keys; do not infer the chunk generation from that sort.
In particular, the typed root key depends on the signed bytes, which in
turn depend on the generation in the layout. Use a single private
leaf-first rule for this fresh batch, keep the remaining order fixed by
the plan, and require the funded issuer to check that the leaf gets the
quoted generation before changing the Store. Keep the typed root last in
the returned record witness because final reread uses that entry.

## Admit and seal under the same owner

When the result is ready, use the existing nonblocking owner admission
and refuse on foreground demand. The original owner must recheck the
capture, settlement, topology, source births, and payment before issuing.
Check the live next generation against the quote. A foreground append can
keep the same canonical root and take that generation; equality of the
root alone does not let the draft survive. Check every new payload and
receipt slot for vacancy and reject duplicate keys, reserved namespaces,
and pending deletions. Require the complete batch to fit the existing
32-object and 2 MiB single-stage caps and the already durable generation
ceiling. Include the chunk, layout and typed root in those caps; charge
framing, exact reads, tail and prefix readback separately as today.

If the quote is stale, any slot is occupied, the owner cannot issue within
credit, or the batch needs a new generation reservation or span, discard
this attempt. Do not re-sign, reserve a new generation, reuse a partially
staged attempt, or switch to two seals while holding the owner. Occupied
same-byte objects are not a fresh batch. Keep the existing two-seal path
as an explicit comparison arm, not a fallback when a candidate fails.

Under that same owner borrow, run the current live checks of all three
selector slots, exact canonical receipt and root, and generation marker.
Use the existing protected Data credit and exact funded Store issue:
chunk and its receipt first, the remaining pairs, one contiguous append,
tail check, one data barrier, and full prefix readback. Finish only after
all submitted payload and receipt frames have verified. On a short write,
failed barrier or failed readback, fence the owner as in the serial path.
Do not retry or supply a staged witness. The draft must not be copied
into another payload staging buffer merely to cross the Pool boundary;
borrow its immutable bodies into the existing frame assembly.

## Keep selection, recovery and reuse separate

None of the new frames is the canonical Pool root or its selector. The
first admissible publication point is still *after* successful staging,
independent signed graph validation, and an exact final root reread. The
owner checks the original attempt and exact births of **all** staged
pairs before selection. The same canonical publisher, final barrier and
cache/open-view installation remain in use. No write can acknowledge
before its existing requested durability floor. Rebake is not an intent
log and cannot borrow dataset intent extents or their recovery reserve.

Ordinary raw replay may discover a valid prefix of an interrupted append.
It must not adopt a filesystem generation merely because it finds a
chunk, layout or typed root frame. Keep the selected predecessor and its
snapshot readable at each pre-selection cut. Valid unselected pairs
consume space until existing reachability and retirement can prove them
dead. Do not refund issued I/O or reset the receipt counter. This design
writes only the current ordinary append range through the same Store
owner. It does not create recoverable independent geometry or assume a
[withheld raw header](../../validation/performance/hosted-singleton/RAW-HEADER-LAST.md)
can exclude an offset from replay.

## Qualification

[`RebakeCombinedStage.v`](../../proofs/local-root/RebakeCombinedStage.v)
models a read-only quote, refusal after ordinary allocation, and the issue
and completion order up to selection eligibility. Boolean inputs stand
for exact checks, not a proof of receipt framing, recovery or Linux I/O.

Run the existing signed Linux loop case with the two-seal path and the
one-seal candidate, both with the same held-worker control. On the
candidate, pause the worker and append a separate foreground object
without selecting a root. Verify that the foreground write completes and
that the now-stale quote refuses before member I/O. Run a fresh acceptance
control with no intervening allocation. Require one append and one data
barrier for staging and verify the exact new receipt, selected file,
snapshot and foreground guard at cold reopen. Inject a short append and a
barrier error and verify old-root reopen and no successor publication. A
damaged predecessor and one-short staging grant must not append. Use an
owner cut after the seal but before selection: the staged typed root must
not become the selected root on cold reopen. An owner cut is not power
loss.

**Is this good enough?** The design removes a staging barrier and a worker
handoff without changing the publication and acknowledgment rules. It still serializes the final seal
against foreground append. On an inexpensive single device, discarding a
bounded draft costs less than making a foreground writer wait during
signing, but repeated discards under load would make rebake useless.
Defer on sustained demand; count spent quotes, completed moves, orphan
bytes and retirement progress. Do not auto-retry or enlarge the batch to
hide poor progress. Compare the longest owner hold as well as cumulative
hold: one larger seal can shorten total time and worsen a foreground
stall. For wide deployments, keep work bounded per genuinely
independent placement and backing queue. Do not batch across unrelated
failure domains in order to save a singleton barrier. No cheap-hardware,
checkpoint-scale or OpenZFS/Ceph performance claim follows from a loop
device result. The matched mounted gate and long-running progress remain
required before enabling the path.
