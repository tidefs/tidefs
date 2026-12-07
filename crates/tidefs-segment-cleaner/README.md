# tidefs-segment-cleaner

Segment-level garbage collection for the TideFS log-structured local object store.

Identifies underutilized segments, ranks them by local cleaning yield, plans
movement of live objects out of fragmented segments, and routes fully-dead
segment freeing through receipt-bound reclaim interfaces.

## Architecture

| Module | Purpose |
|--------|---------|
| `lib.rs` | Core types: `SegmentCleanerService` (IncrementalJob), `SegmentCleanerDriver`, `DeadObjectTracker`, `BackgroundVictimSelector`, `SegmentStore` |
| `cleaner.rs` | `SegmentCleaner` decision engine: liveness queue management, `CleaningCandidate` schedule planning with age/dead-ratio filters |
| `physical_reclaim.rs` | Receipt-bound physical reclaim bridge: consumes `DeadObjectReclaimQueue`, returns `ReclaimReceipt`, and frees through `SegmentFreer` without creating a capacity authority |

## Persistence

`SegmentCleanerDriver` can commit the cleanup queue, recover it, and replay
pending work. Filesystem recovery, allocator publication, and mounted capacity
accounting remain outside this crate.

## Integration Points

- `tidefs-reclaim-queue-core`: `SegmentLivenessQueue` for dead/live byte accounting
- `tidefs-reclaim`: `ReclaimReceipt`, `SegmentFreer`, and receipt-bound dead-object drain inputs
- The caller's reclaim gate checks for snapshot pins before freeing segments.
- `tidefs-incremental-job-core`: `IncrementalJob` trait for background scheduling
- `SegmentStore::handoff_partial_segment` passes partially live segments to
  the compaction authority without relocating their blocks.

This crate is not the compaction, snapshot/deadlist, allocator, mounted
capacity, or release-readiness authority. Keep product-level reclaim and
capacity conclusions in the authority documents, validation claims, and live
issues that own those boundaries.

## Validation

```
cargo test -p tidefs-segment-cleaner
```
