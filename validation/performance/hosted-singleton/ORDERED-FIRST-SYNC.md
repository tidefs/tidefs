# Where the first mounted file sync waits

The first `fsync()` in a wave grew more expensive when the Pool used
split root publication. The detailed trace put the median first sync at
211 ms for 48 files, with 146 ms inside root persistence. The final file
barrier was below 0.1 ms. This points to the work before selection, not
an extra barrier at the end of the syscall.

The probes time the ordinary Linux FUSE adapter and current filesystem
and Pool path. Each run used a fresh 512 MiB singleton loop member and
precreated files. Each wave wrote 16 KiB per open file, synced the first
file, then synced and closed all file handles. Two runs at each width
captured eight waves per run. Both rounds of instrumentation reopened
all files byte-for-byte after clean export. No runtime change or new
recovery claim follows from this trace.

| First-sync span | 2 files, median (ms) | 48 files, median (ms) |
| --- | ---: | ---: |
| Application wall time | 57.93 | 211.25 |
| Adapter preflush | 11.36 | 7.65 |
| Commit buffer drain | 9.68 | 48.09 |
| Grouped Pool seal, inside drain | Not taken | 44.29 |
| Root persistence | 27.77 | 145.93 |
| Encode and validate root graph, inside persistence | 0.32 | 12.41 |
| Combined reclaim plan, inside persistence | 3.55 | Not taken |
| Combined selection, inside persistence | 24.09 | Not taken |
| Separate metadata seal, inside persistence | Not taken | 23.00 |
| Fallback reclaim plan, inside persistence | Not taken | 12.68 |
| Fallback root publication, inside persistence | Not taken | 65.65 |
| Final file barrier | 0.038 | 0.045 |

These are medians across 16 first syncs at each width in the detailed
trace. Nested rows overlap, and medians do not sum. The coarser trace
ran faster: the median at width 48 was 99.37 ms, with 62.00 ms in root
persistence and 26.71 ms draining write buffers. The branch split and
relative cost persisted. Neither round measures the effect of removing a
barrier or isolates CPU time from I/O and scheduling. The owner-lock
probe starts inside the file sync; it does not measure kernel queue wait
or contention under concurrent clients.

The wide waves entered the combined checkpoint decision, then took its
fallback. At that seam, `stage_filesystem_checkpoint` bounds the queue
copy to 64 KiB of encoded debt and 256 newly obsolete entries. The trace
establishes the fallback, but does not measure which bound declined.
The fallback seals metadata before publishing the root and reclaim
update. Increasing the bounds without an exact work and byte budget
could just move the owner stall. Record the declined budget and price
both paths. Then test a bounded way to carry more of the existing seal
into one publication. Require exact predecessor and successor recovery,
full roster barrier and readback, the same mutation refusal, and matched
first-sync and full-wave timing before promoting a runtime change.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Source base | `a3a695a7b3bb2939e631de87ac3f741453cd54dc` |
| Coarse probes | `4ef9949d00a6c2f353196f9f5d76b9592b2976fc` |
| Detailed probes | `4edd47d3cabf6c54f5c21d68a7793e5aa0d56635` |
| Mounted fixture | `18fc0b0fb821e8ba9866d4744198b68b2bde2e67` |
| Detailed binary and fixture manifest | `806c44a15ba74dd0532d6265d6489ab9617f5872306185a08c57cbd04570b503` |
| Coarse run | `343ee6753d2cc2aa67b28b09750173f270110a59e06a20833640fd2d9a9c2ce5` |
| Detailed run | `54a7f04068c8ed31267e564055771b529ff6717706834484a21868ef6d5681fc` |
| Guest kernel | Linux `7.0.0-44-generic` |
