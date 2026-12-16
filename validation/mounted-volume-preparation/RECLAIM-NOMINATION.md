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
