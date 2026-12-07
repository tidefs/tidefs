# Bounded local volume intent: proof scope and implementation constraints

This is a performance design, not an enabled carrier or a new format. The
measured local block path already persists its writes. The goal is to keep
that guarantee without waiting for both root descriptors on every request.
Do not replace root publication with simultaneous descriptor overwrites; the
current reader refuses crash images that such overwrites can produce.

## One owner, two persistence boundaries

- `LocalPool` is the proposed owner of the sequence, log space, read overlay,
  checkpoint and reclaim. `JoinedMember` supplies I/O and receipts; it cannot
  select a commit, and neither can ublk. Reserve a bounded log window **and**
  enough checkpoint space before admitting a write. If the window fills, help
  checkpoint or report backpressure. Unacknowledged debt is bounded too.
- An intent batch authenticates the member, owning epoch and exact base root,
  absolute sequence range, dataset, byte ranges, and replayable bytes. A
  hash alone is not redo data. A successful write, FLUSH or FUA must cover
  every operation promised by that completion. A lost completion can leave
  a replayable batch, but grants no permission to skip verification or
  keep writing after a failed barrier. The current ublk FLUSH returns an
  actual committed-root generation: do not substitute a log sequence or
  report a checkpoint that has not happened. Decide its reporting contract
  explicitly before switching the carrier.
- Checkpoint by applying an ordered prefix to the existing canonical trees
  and publishing with the existing ordered mirrors. Use a watermark bound
  to that checkpoint's bytes, not a second independently writable commit
  pointer. Reads through the same live handle must see acknowledged writes
  immediately; snapshots keep their exact captured state. Operations not
  admitted to the first intent lane (such as snapshot creation, truncation,
  or pack relocation) must drain to a verified checkpoint before crossing
  the serialization boundary. Do not mix an overlay with a root-only reader
  and silently return an old value.
- Recovery under the member's exclusive lock first validates the selected
  checkpoint, then validates and replays its complete suffix in order before
  export or predecessor-dependent allocation. Read-only import and native
  readers must either observe that same state or refuse when redo is needed.
  The recovery image can contain complete batches for which no reply was
  delivered. A torn last unacknowledged batch must not partially apply.
  Refuse a gap before a verified later record, mismatched bindings, and an
  unreadable record required by a known receipt floor. An undetectably lost
  final acknowledged record is excluded only by the specified media durability
  contract, not by checksums. Media corruption is a separate fault model.
- Reuse log space only below the minimum watermark over **all** recoverable
  checkpoints, not just the tip. Reclaim of data frames and pack placements
  must also protect existing pins and any still-needed log data or reserved
  checkpoint workspace. An exact absolute sequence and epoch distinguish
  old contents at a reused offset. Refuse sequence exhaustion; do not wrap
  into an old binding. Checkpoint, crash before trim, and replay must not
  apply operations already included in the recovered root.

## Reuse the right existing code

`crates/tidefs-intent-log` already encodes checksummed records and segments.
Its filesystem `IntentLogRecord::Write` carries an inode and a hash, not
canonical-volume redo. Its reader also supports truncated-prefix replay;
that behavior cannot authorize a whole-batch receipt. Reuse the framing
where the contract matches, but check a complete envelope and its exact
binding before admitting any redo. Do not create a second pool writer or
reuse the older `tidefs-local-filesystem` owner as an implicit fallback.
Placement, exact redo encoding and an integration path for existing readers
are deliberately not specified by this model. When those are chosen, update
the active writers, readers and fixtures together without a version bump.

## Checked now, and what must still be checked

`IntentWindow.v` and `check-flush.py` check four consequences of the abstract
contract: a new reservation cannot overwrite an uncheckpointed slot; the
checkpoint and retained log compose to the exact stable prefix; changing
which valid prefix has checkpointed does not change the result of ordered
replay; and eligibility and acknowledgement require the exact serial and
successful write, sync and readback. The model assumes stable bytes after a
successful barrier, an exact checkpoint/prefix correspondence, an authentic
ordered prefix, nonwrapping counters, and the correct minimum watermark.
It does not prove that the pool supplies those inputs. No Rust guard uses
this model yet.

Before enabling the lane, refine the model against the actual admission,
readback, replay and reclamation code. Separately exercise real block attach,
crash after acknowledgement before checkpoint, tears across log and root
boundaries, replay after checkpoint before trim, same-FD overwrite and
readback through more than one log rotation, retained snapshots and live
reclaim. Verify exact bytes and bounded space. Then compare optimized TideFS
against same-host OpenZFS under equivalent durability, and run and time the
applicable mounted filesystem tests before lifting the performance gate.
