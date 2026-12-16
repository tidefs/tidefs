# Bound the reclaim scan before a mounted volume write

The owner limits the number of reclaim candidates handed to the ordinary
drain. That limit does not bound how many rows the scan can reject first.
The ordinary drain ignores filesystem metadata rows; the checkpoint owns
their retirement. A metadata-heavy queue can make the owner walk far more
rows than the handoff limit while a volume write waits.

The trial bounds the scan before a mounted volume write to four visits
per requested row, at most 1,024 visits. It advances the cursor to the
last visited row when a batch contains only filtered or protected rows.
If the suffix is empty, the scan wraps without spending a second visit
budget. The owner still verifies and persists reclamation exactly as
before. The trial leaves ordinary idle reclaim and commit-time drains
unchanged.

The raw two-member test staged one protected row, five metadata rows, and
one absent extent. A one-row turn advanced across four metadata rows
without modifying either queue, changing the selected generation, or
withdrawing the read view. A later turn reached the absent extent. With
intact queue pages, that turn retired the extent and read-only reopen
recovered the retained file and the exact remaining queue. With a missing
selected page, the turn refused and fenced without moving the cursor or
changing member frontiers. Rocq checked the visit bound, filter, and
progress past a rejected prefix. It does not check the live cursor or
persistence.

The Linux release suite reported 51 passes, four failures, and 12 skips
on both the unchanged control and the trial. The same four unlink/reclaim
assertions failed on both. The targeted mirror test passed. A separate
block-enabled CLI run mounted a two-member mirror, attached a named ublk
volume, and recovered exact file and volume bytes after clean reopen.
That smoke did not observe the bounded branch under sustained pressure.
It does not qualify latency, throughput, crash recovery on the mounted
carrier, or comparison with OpenZFS.

Leave the trial off `master`. Trace visited rows under metadata-heavy
mounted pressure. Measure volume write and sync latency, queue debt and
export across the same workload before accepting a new default.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Unchanged control | `20dba89e231a4da241fcc1fdf100b9c71943ecc0` |
| Trial and proof | `210987cf3f1c96717adb2dffa3434576e269649a` |
| Control suite | `8be2e5a7c12ae09336b6a9a4ca86d497ac73a2572f05e231895f47bbc74eb0cb` |
| Trial suite | `45f41d02eca1b1f238689b5683c645e387100af0f659cd4eb7713e622e46032c` |
| Mounted Linux smoke | `ce4fc035329657ac2476cceffd9724b5daeab2a86492ba1538c6f94db32ca99a` |
| Mounted binary and fixture manifest | `6556fce9be61356950a37d209a30889d3c58aec9f1010a3cab4c0a394b9a4ad8` |
| Rocq compile and kernel check | `062653473c260b0eb4d2a00e32e98db742ad804493f62a0b58b9519452b07219` |

## Exercise the scan through ublk writes

A same-binary pressure pair reached nomination through ordinary writes to
a named ublk volume on a two-member Linux FUSE mirror. Each arm ran 192
rounds on fresh 64 MiB loop members. Each round overwrote and synced
512 KiB through FUSE, then overwrote and synced one 4 KiB volume block.
The volume rotated through 16 addresses. Each round also read an unrelated
64 KiB guard file. Both arms exported and reopened read-only. The last
file image, the guard, every written volume block, and a volume hole
matched exactly. Neither arm refused a write.

The owner entered the pre-volume hook for every write, but only six
writes in each arm saw a due checkpoint. Most due turns selected a
checkpoint without calling the ordinary nomination scan. The largest
observed drains removed 960 queue rows with the cap and 950 without it.
Those counts describe the mounted queue, not physical bytes made reusable.

| Arm | Pending rows at each scan | Rows visited to nominate 16 | Elapsed (s) | Volume write p95 (ms) | Volume sync p95 (ms) | Export (s) |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| Bounded | 963, 966 | 24, 33 | 113.90 | 71.23 | 148.01 | 0.817 |
| Uncapped scan control | 956 | 27 | 115.49 | 45.12 | 121.78 | 0.404 |

None of the scans reached the 64-visit cap. The test did not arrange the
metadata rows in a contiguous prefix. The observed scan width tracks
row ordering, not total debt. Do not treat the timing from one traced
pair as a cap regression or improvement. No process cut or matched
OpenZFS run was made. Keep the candidate off `master` and do not repeat
this workload as a cap benchmark. A targeted follow-up would need a
durable metadata prefix that actually makes the uncapped scan exceed
64 visits on the mounted path.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Instrumented CLI source | `76348308fad89fcfae04b2243dfdc68909ba6f0b` |
| Mixed mounted fixture | `2b6885713e55b1724f4578a265fda3ec2d22bb0a` |
| Binary and fixture manifest | `7c26fee584552ae4fd774b322074e53cd127f71f7974c2c0ae61477800118eb5` |
| Bounded mounted run | `6e8ad0fc8035a06b05c16af54b19f0e23ce711a4a9d1449c5efa242b1fb6dd9e` |
| Uncapped scan control | `fe327ba11629e229a45b527cbdb6f93a806c9fb6bebba2fe706d48ccca749e54` |
| Guest kernel | Linux `7.0.0-44-generic` |
