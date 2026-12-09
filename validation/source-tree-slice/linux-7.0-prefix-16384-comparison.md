# OpenZFS comparison on the 16,384-file Linux source prefix

The installed default build from `tidefs/tidefs@9f296336` and OpenZFS 2.2.2
each ran three times, alternating pair order. Each run used a fresh 12 GiB sparse member
on the same ext4 guest and the same warmed Linux 7.0 archive slice. OpenZFS
used `sync=standard`, with checksums and cache flushes on and compression
and atime off. Median elapsed times:

| Phase | TideFS (s) | OpenZFS (s) |
| --- | ---: | ---: |
| Extract | 66.44 | 1.72 |
| Extract and explicitly fsync every file and directory | 78.67 | 2.73 |
| First list / lstat / byte pass | 3.75 / 2.29 / 13.93 | 3.08 / 1.06 / 5.60 |
| Second list / lstat / byte pass | 3.66 / 2.04 / 12.59 | 2.45 / 0.55 / 2.36 |

All six runs matched all 17,314 paths, types, modes, sizes, 88,510,127 file
bytes, and five symlink targets on both passes. The checker killed the
TideFS owner immediately after the final directory fsync, observed exit 137, and verified
from a fresh mount. OpenZFS used clean export and import. The comparison
ends writes at the application fsync boundary, not at equivalent close or
recovery guarantees. One TideFS extraction took 373.55 s with 27.5% guest
CPU steal through sync; the other two took 66.44 and 59.97 s. This does not
establish a build regression or qualify the full archive.

A separate lossless trace on the same TideFS build saw 22.21 s in exact
backing-member syncs inside tar's close callbacks over a 54.48 s window.
Seven slow writes spent 6.04 s in commit, including 3.63 s in filesystem
persistence and 1.94 s in foreground reclaim. Both readbacks matched after
the owner cut. A brief concurrent traversal makes this run useful for
attribution, not an isolated timing arm. The full-archive gate stays closed.

The installed build also passed both mounted close fault fixtures. One
refused member append reached the target close as `EIO`; after syncing and
killing the owner, both passes recovered three acknowledged files. One
refused member barrier reached the target close as `EIO`, and file reads,
file and directory fsync, and a new create refused before reopen. Both
passes recovered the prior acknowledged file. Neither case tests power loss
or grouped close error attribution.

## Inputs and evidence

The prefix ends at the 16,384th regular file in `linux-7.0.tar` archive order.
It includes every preceding directory and symlink. It is not the selftests
slice. The canonical checker used the same archive and oracle on both
filesystems.

Prefix archive SHA-256:
`f0750b971f33932a421cd14211222a288a3a5b59e318a08485709f273b4d3f3b`.
Oracle SHA-256:
`bdc20eed4dc99f80a6912fe97de03251fa529d2ed59ca6968289d0521e0a365d`.
Installed CLI SHA-256:
`bcbb4945c71538b320b4f17aba6c0cae0cab6da1ef92e57f4dd058078eb02fef`.
Mounted close fault log SHA-256:
`bbd4033417748c168040d90f0c45333450b325121708b47251f0c33c27d64363`.
Comparison log SHA-256:
`aab589ff7c274d04dfe1dd742457109ffe76134b7dd7ece12d0bd3378485285d`.
Extraction trace SHA-256:
`41b4bdca564d5dd5fb3b5eef950e1e2b2e4a8ec60ec22c04756230681338eb00`.
