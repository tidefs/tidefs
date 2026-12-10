# A clean FUSE close need not wait for another file's receipt

A clean write-through `FLUSH` completed while a different file's receipt
held the append frontier. It released the close caller's POSIX lock. A
buffered dirty `FLUSH` in the same Pool still waited. The prototype does
not change `fsync`, media layout, or the point at which the owner can
acknowledge a durable write.

## Admission and failure controls

The candidate checks the exact live handle, the selected dataset's inode
state, adapter dirty owners and same-inode deferred work. It rejects a
fenced owner and leaves writeback-cache mounts on the existing path. It
uses the same close-time lock cleanup as normal `FLUSH`; it does not mark
an inode clean, start publication, or release a file handle. The
[model](../../../proofs/local-root/MountedCleanFlush.v) checks the clean
admission predicate and independence from a foreign append. It does not
model Linux locking or assign a durability floor to `close()`.

On disposable Linux, all three cases held the raw singleton's receipt
on the shared write service before its member write. The fixture read
both canonical selector copies and confirmed that neither changed
while held. It observed actual FUSE `FLUSH` ingress and admission, not
just process exit. The separate lock observer saw a conflicting POSIX
lock before close through `F_GETLK`.

| Case | What happened while held | What happened afterwards |
| --- | --- | --- |
| Option off | Clean and dirty `FLUSH` parked; the conflicting lock was still visible | Close released the lock. Both writes were explicitly synced and recovered byte-exact after owner kill, without export |
| Option on | Clean `FLUSH` replied and the observer saw `F_UNLCK` before the receipt advanced; dirty close did not reply | Both writes were explicitly synced and recovered byte-exact after owner kill, without export |
| Option on, provider killed | Clean close and lock release passed at the same hold point | Queued dirty close, the blocked same-inode close and a later clean close returned `EIO`. The selector copies were unchanged; after owner kill both files reopened empty, with the old guard intact |

A second close on the write's own inode did not return across the hold.
Linux could delay sending that `FLUSH` before ingress; this is not evidence
that the owner admitted and parked the same-inode request. The first
fixture revision required such ingress and failed on both roles; the
final fixture separates the two observations. It also keeps the lock
holder process alive after close so process exit cannot supply the
observed lock release.

## Matched mounted workload

The [original selector bracket](SELECTOR-TIMING.md#after-separating-handle-registration)
ran unmodified: four clients, 16 precreated files, one ordinary 64 KiB
write and full `fsync` per file, followed by directory sync and two exact
passes after read-only reopen. The two TideFS roles used the same Linux
build and selector continuation; only clean `FLUSH` differed. The
reference was OpenZFS 2.2.2. All rows checked 1,048,576 bytes per pass.

| Role | Exact runs | Median MiB/s | Median file p95 | Median close p95 |
| --- | ---: | ---: | ---: | ---: |
| TideFS with clean `FLUSH` | 3/3 | 0.240 | 1,511 ms | 308 ms |
| TideFS without clean `FLUSH` | 3/3 | 0.197 | 1,759 ms | 603 ms |
| OpenZFS | 3/3 | 5.566 | 61 ms | 0.022 ms |

In separate routed runs, 16 of 16 workload `FLUSH` requests used the
clean path with the option on and none parked. With the option off,
9 of 16 parked. `FLUSH` ingress-to-reply p95 was 1.081 ms and 617.905 ms
respectively. This identifies work removed on the exact carrier; it is
not a claim that the full median speedup is causal. The guest reported
34–37% steal during the timed write windows, and much of the remaining
latency is outside the clean `FLUSH` handler. The private runtime stays
out of `master`; the matched OpenZFS gate did not pass. Attribute the
remaining owner sync calls before changing persistence barriers.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime source | `041e0c5e4d0da5bc472f604540bcb085f3a62fa8` |
| Mounted hold fixture | `f041b0906310f71bc4f327de581077a6b0910a72` |
| Matched workload fixture | `eb11184298d827bf1a014574ba0f357ad7beed4f` |
| CLI | `eae05464f94745824e898bb0ab72585b0afe8a0868216143464ebf5151e9bbd9` |
| Host provider | `aa18372d7502d860bdffd09dd13acbe86ef0727d7199e848e1ce32f9c97b93dc` |
| Retained log manifest | `9ea45ace5a8d70de527d9cee39ef7159825585f9e78bf460beda2a96006cda4c` |
