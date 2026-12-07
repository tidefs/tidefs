# TideFS product backlog

The [README product contract](../README.md#product-contract) defines the product. This file orders the remaining work, not the features TideFS supports today. The [review register](REVIEW_TODO_REGISTER.md) tracks longer-lived architectural debt. Neither is a substitute for testing the installed product.

## Delivery order

1. **Use and recover a local filesystem.** From an installed `tidefsctl`, create, mount, load a real directory tree, list and read it, fsync, snapshot, export, and reopen. Repeat with two members and loss of power during a mutation. Compare representative extract, read and timed xfstests workloads under the same durability contract. Prove valid writes don't fail with space left, and that snapshots and open files see the right bytes.
2. **Use and recover a local block volume.** Create and attach a named volume, make and mount ext4, exercise durable I/O, then detach and reopen with exact contents. Prove bounded-space reuse under an unchanged open attachment, exact durable recovery after cuts, continued access to snapshots, and no authority return while Linux still has an opener. Compare throughput, p95 and applicable timed xfstests with OpenZFS on the same host and equivalent durability. An untimed pass or one unusually noisy run does not qualify.
3. **Run live packs through the same pool owner.** Configure immutable local and S3-compatible backing, move/coalesce/retire packs with bounded observable jobs, and physically reuse space without reopening the mount, block attachment, handles or snapshots. Check the actual reuse and separate cold recovery. The namespace and block frontends share the pool transaction/replay/placement authority; a copy or catalog change alone is not reclaim. Move authority to the native carriers only after the userspace gates pass.
4. **Operate the clustered modes.** Start and reopen from installed services, mount and export with two or more nodes as specified, verify bounded authenticated reads, and exercise voter and route loss, holder death, retry, fencing and safe handoff. Demonstrate that losing authority stops old writes before a successor can commit. Keep local modes independent of cluster services. Test node and cluster pack jobs, including cancellation or retry across handoff.
5. **Qualify the installed release.** Exercise setup, truthful health/status, scrub, device replacement, bounded full-pool behavior, backup/restore and documented recovery on the supported deployment paths. Publish only carrier behavior that passed its actual acceptance checks.

Work in connected operator flows. Land scoped, tested commits on `master` by normal non-forced fast-forward; after concurrent work lands, reconcile and retest the affected paths. A task may carry a short checklist here when it helps coordination. Don't recreate a ticket or PR gate around each commit. GitHub numbers below are migration provenance, not a workflow dependency, and their administrative closure does not mean the underlying work shipped.

## Work carried forward

Each row names a concrete concern to check against current `master` before doing it again. Some source branches already contain a candidate or part of the fix; no row asserts a current failure solely from historical reports.

### Local filesystem: data, durability and speed

| Origin | Carry-forward work |
| --- | --- |
| #2644 | Batch durable content receipts; verify the ordinary mounted sparse writeback path and unchanged generic/074 deadline. |
| #2646 | Missing CLI in mounted crash tests must fail setup, never report a pass. |
| #2647 | Exercise real O_TMPFILE through FUSE and verify orphan cleanup after a crash. |
| #2686 | Make source-tree extraction, listing and warm reads usable on the ordinary local pool mount |
| #2693 | Document actual per-file fsync, directory fsync and explicit pool barriers; do not promise Linux syncfs dispatch on plain FUSE. |
| #2695 | Preserve warm data pages across read-only opens on the exclusive local noatime mount |
| #2697 | Remove per-file close serialization without losing mounted write errors or durability |
| #2703 | Project local inode attributes from one lookup on the ordinary mount |
| #2716 | Commit and reopen mounted trees whose authenticated transaction manifest exceeds one object |
| #2720 | Raise the default mounted inode limit above a Linux source tree |
| #2721 | Restore writable FUSE recovery and fsync after losing an unsynced symlink |
| #2722 | Avoid whole-tree logical capacity projection on every write to an uncapped local pool |
| #2732 | Avoid whole-namespace quota lineage walks when no directory quotas exist |
| #2733 | Avoid one member sync per retired intent object on mounted commit |
| #2736 | Resolve one mounted pathname component without cloning its live directory |
| #2738 | Stop rebuilding mounted dirty-page indexes for each inode at export |
| #2739 | Resolve committed extent-map ownership once per inode during mount recovery |
| #2744 | Restore the adapter regression gate and verify mounted writeback data behavior |
| #2746 | Avoid rebuilding page lifecycle indexes on automatic cache capacity eviction |
| #2755 | Use a single exact barrier for immutable semantic roots before canonical publication |
| #2759 | Use a real two-member local pool; distinguish allocator exhaustion from I/O failure and reconcile statvfs with physical admission. |
| #2760 | After dirty shrink, sparse regrowth must return zeros through buffered write, copy and setattr paths, before and after reopen. |
| #2762 | Avoid linear inode ARC scans and recency memmove on mounted reads |
| #2767 | Limit FUSE release dirty-page ownership queries to the requested inode |

### Local pool lifecycle, retention and jobs

| Origin | Carry-forward work |
| --- | --- |
| #2650 | mount: export and reimport administratively offline pools cleanly |
| #2652 | mount: keep live-owner pool status truthful after administrative online |
| #2701 | Report pool-create lock contention without attributing it to TideFS |
| #2734 | Diagnose mirrored directory-store preflight refusing the replica before marker comparison |
| #2740 | Avoid separate per-root slot sets during canonical retained verification |
| #2745 | Keep protected local reclaim entries in place during foreground commit |
| #2749 | Avoid two backing reads per small strict receipt record at Pool reopen |
| #2751 | Avoid rebuilding an entire retained-object union for each foreground reclaim batch |
| #2752 | Ordinary Pool export can hang waiting for FUSE receive after mount detaches |
| #2753 | Scrub the selected committed root of an ordinary mounted filesystem |
| #2757 | Run already-durable reclaim work off the mounted foreground commit path |
| #2761 | Complete mounted reclaim batches with one compact B+tree rebuild |
| #2764 | Ordinary mounted Pool refuses documented snapshot hold through its live owner |
| #2777 | Use receipt-backed roots to protect mounted reclaim on multiple members |

### Local block volume and shared transaction owner

| Origin | Carry-forward work |
| --- | --- |
| #2691 | Use actual ublk, equivalent durable 4 KiB writes and fresh paired throughput/p95 evidence; verify the working set does not exhaust space. |
| #2715 | Stop idle named ublk detach from spending the entire drain deadline |
| #2731 | Canonical ublk detach can strand the disk when a Linux device probe is still active |
| #2770 | One per-imported-pool transaction/TXG authority orders frontend mutations and pool metadata, with one durable prefix and replay path. |
| #2771 | Bound work by admitted mutation and dependencies, not pool size or current dirty debt; prove real full/in-flight behavior. |
| #2772 | Exercise bounded memory, bytes and jobs under Linux FUSE and ublk pressure before increasing queue depth. |
| #2776 | Prove new allocations reuse retired physical space without detaching ublk and preserve snapshots and cold recovery. |
| #2780 | Measure load and durable staging for sparse 4 KiB writes on named ublk; avoid whole old-chunk amplification. |

### Cluster custody, operator services and recovery

| Origin | Carry-forward work |
| --- | --- |
| #2710 | Run and reopen the clustered block quorum from tidefsctl |
| #2713 | Do not return delegated block authority while Linux still has an opener |
| #2719 | Run the quorum-authorized RDMA frame source from tidefsctl |
| #2724 | Keep the delegated ublk descriptor under TideFS custody |
| #2728 | Switch clustered block attach to quorum and remove Pool-lease export |
| #2729 | Avoid rescanning all receipts on a monotonic Pool generation reservation |
| #2735 | Keep clustered reader startup and cold frame loads stable across voter route loss |
| #2737 | Keep numeric block detach from deleting a quorum-managed ublk slot |
| #2743 | Resolve unknown outcomes after voter response loss before a client retries a write. |
| #2750 | Retain durable quorum behavior across checkpoint/compaction beyond the prototype entry ceiling. |
| #2756 | Attach usable canonical cluster volumes with bounded authenticated reads |

### Unreleased cutover and removal of unused paths

| Origin | Carry-forward work |
| --- | --- |
| #2709 | Update every active caller and remove superseded unreleased paths; do not add migration readers or bump format versions. |
| #2768 | Remove detached Rust modules and stale reclaim source checks |
| #2769 | Remove test-only statfs projection from the block allocator |
| #2773 | Delete the unstarted local filesystem writeback worker |
| #2774 | Remove retired Forgejo command aliases from xtask |
| #2778 | Remove the detached DataCleaner reclaim prototype |
| #2779 | Remove no-op legacy segment drain from local object store |

## Candidate code from closed pull requests

These are source pointers, not accepted or merged changes. Keep the existing branches; compare each head to `master`, then port only still-needed changes and run the relevant carrier checks above.

| Origin | Candidate | Head commit |
| --- | --- | --- |
| #2645 | local-fs: batch prepublication content receipts | `4c01859960030f83c7e0e64695acaac6fcba5878` |
| #2648 | validation: fail closed mounted crash recovery setup | `3a7a7d99d1616a1704bf938cbd29b3ef52324ce3` |
| #2649 | fuse: dispatch mounted tmpfile requests | `39bb2ded53ba20f9c4f6608c41e9ac704d515675` |
| #2651 | local-fs: restore commit-group rollback state | `0f7aeca5d5c8a917c359036b2d4adca0e1b56c5e` |
| #2653 | live-owner: keep pool status truthful after admin online | `7fa5afb482096dec08fc838f4da566655b45416e` |
| #2655 | WIP rebuild: ignore detached predecessor fallback | `0de58ad35cfebe8e7b3e2f8a4ce2f074dfde1f00` |
| #2763 | Keep truncated bytes out of buffered file extensions | `e2654f8e67a5d1722f9a83c4ff5caf9362a86f94` |
| #2765 | Batch immutable semantic-root writes before canonical publication | `5eb9ad171ff0388fe52f823f9d6a26c46f3085b2` |
| #2781 | Remove allocator-only statfs projection | `2b99379ed41ec16821f4c4e81c959830f3d73e69` |
| #2782 | Delete the unstarted local filesystem writeback worker | `01a2d3726e09aec1784e8f06ce51ea1122d2528f` |
| #2783 | Remove retired Forgejo command aliases from xtask | `8fff79425cc3a0ef516548526f2047058840c486` |
| #2784 | Remove the detached DataCleaner reclaim prototype | `1c681dc5460a2089553941148454091f66ac108d` |
| #2785 | Remove detached Rust modules and stale reclaim source checks | `f84e32a05bd66c19adfd39133427514166d6203a` |
