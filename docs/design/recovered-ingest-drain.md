# Restore ingest drain credit before admitting writers

A replayable filesystem ingest reply promises more than readable staged
bytes. After restart the Pool must still be able to finish the acknowledged
work without taking space from another writer or spending allocator recovery
space. Restore that obligation before opening writable admission. Keep
ordinary `fsync` on the existing direct path until this works on the mount.

This design covers filesystem ingest, not the existing replayable block
volume. [`PoolRuntime::open`](../../crates/tidefs-pool-runtime/src/lib.rs)
verifies the selected Pool composition and initializes an empty
[`PendingPayload`](../../crates/tidefs-pool-runtime/src/pending_payload.rs).
A `PayloadClaim` belongs to that runtime incarnation and disappears on
restart. It can stop a staged append from consuming a live sibling's
space, but it does not restore a selected obligation. Neither mounted
replay nor a writable child can be the first place that obligation is
counted: volumes, other datasets, and Pool maintenance share the allocator.

## Protect one bounded stream before acknowledging it

Start with one explicitly admitted filesystem stream on a plain raw
singleton. Prefer direct placement. If the final layout can reuse the
staged bodies, keep their exact receipts; do not copy the whole stream to
earn the same protection. Leave the first release candidate disabled if
direct placement avoids both the copy and a comparable durability barrier.

1. Select the stream's bounded reservation through the existing Pool
   publisher before issuing any replayable reply. Bind the descriptor to
   the Pool, dataset, stream birth, base and permitted coverage epochs,
   exact member geometry and protection policy. Reserve room for the log
   head and retirement separately from the stream payload. No new object,
   log, or wire format is selected by this design.
2. Reserve finishing space on the members that will actually write the
   remaining bodies, maps, receipts, commit and retirement records. Use
   the allocator's current framed bounds, exclude its recovery space, and
   keep peer claims and filesystem grants intact. Also reserve completion
   custody and [service](deferred-service-budget.md); neither is a byte
   credit. Hold a conservative upper bound for the whole bounded stream
   rather than adding a Pool selection to every small log advance. A
   stream that outgrows its reservation cannot publish a larger head.
3. Follow the [dataset intent contract](transaction-writeback.md#reserve-a-persistent-intent-log-per-dataset)
   for the actual reply point. The durable head, under the selected
   descriptor, must bind the exact logical sequence and recoverable
   payloads or their exact births. A prepared record, successful write,
   or member barrier alone does not grant replay authority. Do not select
   a second independent authority for the same effects. Final-layout
   completion still requires the final placement to be selected.

A single bounded stream need not take a new Pool lock on each write. The
owner can publish one fixed reservation and permit only the log advances
that fit inside it. Do not refund slack after a favorable measurement or
shrink the chosen failure policy while work is owed. To start, forbid
relocation of the protected region and changes to its roster while the
stream is live. A later policy change must transfer the exact liability in
an authority transition, not just reprice the old bytes on the new roster.

## Recover the exact liability under the Pool owner

Keep new mutation admission closed while establishing the selected Pool and
log authority. Existing authority recovery may run before the hold is
restored only if it cannot spend the reserved finishing space. Otherwise
protect the hold earlier or refuse the layout. Bind reconstruction to the
same recovered allocator owner that will admit new work. A preliminary
read-only inspection or a result from another import is not an admission
ticket. A recognized descriptor with invalid or
underfunded debt fails writable admission rather than behaving like an
empty stream. Unrecognized required format must refuse import.

For this slice, validate the bounded selected descriptor, head, ordered
records and exact operand births. Do not search append history by sequence
or key. Treat a gap, damaged covered operand, mismatched stream birth, or
unpriced member as an error. Compare the selected filesystem root's exact
coverage to the durable log head. An unrelated Pool commit must carry the
stream descriptor and the current coverage forward; a newer Pool
generation alone covers nothing. Count records beyond the covered prefix as
unfinished. Keep a retirement hold on covered intervals whose log space has
not been retired. Do not spend room reserved for later log advances just
because the current head does not yet need it. Prepared attempts are not
replay authority, but their bytes still occupy space until safe reuse.

Reconstruct the persistent per-member hold before constructing a writable
carrier, admitting a new grant, or invoking the ordinary reclaim resume
in `PoolRuntime::open`. The allocator must subtract that hold from *all*
new allocation and placement paths, not only from `statfs` or filesystem
write admission. A writer may convert only its own exact claim alongside
the allocation it funds. Do not restore an already occupied byte as an
additional finishing charge if exact verified reuse or accounting proves
it no longer needs to be written. If uncertain, keep both occupancy and the
remaining finishing bound and refuse new admission if their sum does not fit.

## Make restart use the same space

An ordinary append grant that fits once does not fund arbitrarily many
crashes. A drain can consume a prefix, crash before selection, and return
with both an unfinished obligation and less free space. Start with staged
bodies that already satisfy final placement. Use the durable record to find
their verified births without a scan; commit their mappings through the
ordinary publisher. Final control writes need the same restart property:
their reserved range or exact re-entry identity must be known before issue
and legal to reuse once custody ends. Do not fall back to appending another
copy of a prepared prefix. Until the allocator can prove that restart
property for control records too, a residual reserve cannot enable a
replayable acknowledgement. The first implementation may have no eligible
geometry. Fence on uncertainty and report the shortage; do not promise
progress through lost media.

| Cut | What a fresh owner can do |
| --- | --- |
| Before a durable head advance | Ignore the prepared interval as replay authority. Keep any attempted occupancy until safe reuse. |
| Durable head, before final root selection | Revalidate and restore the unpaid finishing bound. Resume only through the reserved path; do not let an ordinary writer take it. |
| Final root covers the interval, before durable log retirement | Do not replay covered effects. Keep the remaining retirement reserve and the log region pinned. |
| Exact durable retirement, with provider custody ended | Release the corresponding liability. Do not free physical bytes that are still linked or whose births are not reusable. |

A clean stop or crash does not manufacture evidence of request completion.
A new owner may rely on the kernel release or provider fence it actually
observes, not on loss of contact with the previous process. Don't recycle a
stream ID, a log position, or a staged birth from an earlier incarnation to
make a retired sequence appear current. Treat selection uncertainty through
the existing strict recovery path. Nothing here changes dirty close errors,
allows a weaker sync at saturation, or publishes an `fsync` from unselected
staged data alone.

### The current singleton publisher does not reuse an unselected prepare

The ordinary raw singleton publisher verifies the current predecessor,
then allocates a generation and appends the root and its prepared receipt.
Reopen can recover the predecessor without recovering a retryable append
reservation. Completing a partly selected multi-member decision is a
different authority path; it is not permission to promote a wholly
unselected singleton prepare.

Two Linux loop trials [measured the same new control occupancy on every
attempt](../../validation/performance/hosted-singleton/DIRECT-INGEST.md#retry-an-unselected-control-append).
The first two attempts prepared the exact same root payload and faulted
before selection. Each used a fresh root and receipt birth. Cold reopen
kept the predecessor. Only the third attempt selected the successor.
Reusing staged data does not fix that control-space leak across retries.

Keep the current publisher for direct ingest. Before enabling replayable
replies, require an exact re-entry contract from the Pool control allocator:
identify the held range and original operation before issue, verify any
prepared births against the same selected parent and closure, and bound
both retry and cleanup without spending a fresh ordinary prefix. If the
exact prepare is incomplete, use only a separately proven safe, reserved
retry range; otherwise refuse this geometry before acknowledging. Do not
pick a prepare by equal payload bytes, by the newest record, or by the
presence of a valid receipt alone.

## Check the recovery boundary on the carrier

[RecoveredIngestDrain.v](../../proofs/local-root/RecoveredIngestDrain.v)
checks the capacity gate, exact retirement identity and cuts, and the space
trap when prepared occupancy survives a failed attempt. It assumes verified
selected rows and correct per-member costs. The model does not prove that
any current allocator can repeatedly drain or that all writers use the gate.

Use a mounted disposable raw singleton with a real sibling volume. Hold
just enough append space that the sibling request fits only if it can spend
the ingest reserve. Cut before the durable head, then after the head but
before final coverage. On fresh import verify that the latter case protects
both the ingest cut and the sibling's earlier acknowledged bytes, and
refuses new allocation against the restored reserve. Repeat the cut after
partial drain to show that recovery does not consume another fresh prefix.
Cut after final coverage and before retirement; assert no second replay and
no early reuse. Verify exact bytes, sparse layout, and selection, then test
that the capacity becomes available after retirement. Include a bad birth
or mismatched policy and one member short of reserve. A process kill is not
a power cut or evidence of device failover.

**Is this good enough?** On inexpensive hosts, the reservation must stay
small and optional; it must not buy faster replies by holding most of a
nearly full device hostage. Prefer exact reuse and direct ingest to a second
full copy or a second media requirement. On wider systems, charge each
shared member and selector and bound recovery work, not just the number of
streams. Compare the same replay and final-layout floors against matched
OpenZFS or Ceph as applicable. Include steady-state writes, p95 sync,
import, full drain, retirement, and peak occupied space. A fast reply that
slows checkpoint drain or exhausts retry space does not qualify. The
[direct-ingest evidence](../../validation/performance/hosted-singleton/DIRECT-INGEST.md)
does not clear that gate. This is a prerequisite, not a feature enablement.
