# One deferred provider body on the current FUSE path

The private Linux candidate handled an ordinary buffered 64 KiB FUSE
write to a previously empty file. After reserving one raw range, it
returned to the FUSE session loop with the write reply still pending.
That loop watched both the kernel channel and provider completion; it
started no per-mount I/O worker. The Pool alone published the chunk
locator and normal content manifest. The test stopped the actual
provider write worker at `fdatasync`, after it wrote 65,804 bytes at
member offset 133,685,248. It used a fresh 128 MiB disposable image per
case, with writeback cache disabled and `noatime`.

| While the provider was held | After release or cut |
| --- | --- |
| A separate client opened an existing file on the same mount and read exact bytes; the writer had not returned. | The writer's `write` and `fsync` returned. A cold read-only mount returned exact bytes for both files. Flipping byte 133,685,599 in the provider frame caused strict cold mount to refuse without changing the image. |
| The same open/read completed; then the submitting owner was killed. A replacement read-only mount refused while provider custody remained and did not change the image. | After the held provider was killed, a cold read-only mount returned the empty predecessor and the exact guard. |
| The same open/read completed, and an intervening `CREATE` succeeded before release. | The writer got `EAGAIN` when the generation no longer matched. The original and the new file both reopened empty; the guard was exact. |

The corruption check matters: an earlier attempt deposited the provider
frame under the parent manifest key instead of the child chunk key. Fresh
ingress and a clean reopen alone did not catch that mistake. The final
run binds the mounted file to the exact provider frame and tests that
dependency by changing only that frame.

This is not two same-mount body writers completing independently. The
same-mount read used the normal mounted path, not the host read lane.
Pool generation is checked conservatively: even an unrelated create
makes the pending write stale. Reservation and publication still have
synchronous media work under the owner. There is no power-cut result,
range reuse, performance comparison, or product activation here. The
next gate needs disjoint per-file custody and inode-scoped revalidation
so two ordinary writes, not just a write and another request, can make
progress without weakening ordered publication.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `34ee31222` |
| Private runtime build, including the correct chunk key | `c48476735c75afbf127051f3f0556cadd41cc2c7` |
| Final private fixture | `20a0d8065da5487ba26f80282aa4802ec508dc67` |
| Rocq pending-reply model | `9bce6babe` |
| Linux `tidefsctl` | `7102f57109cfd000c05efbca698b575af1cfccbab9aae78a74162a5b764ac410` |
| Linux provider | `47f5e3f5c5d3a1bd39e5c5354f1fbf3748e339fc135d8a70531674ebf17ea0e8` |
| Retained log manifest | `b6f975ab53966c86ca1c2863adf13e23d22dfa073d37d4f55d6808f34acf17a3` |

The [two-writer follow-up](CURRENT-TWO-BODY-WRITES.md) tests separate
body slots and ordered selection on this mounted path.
