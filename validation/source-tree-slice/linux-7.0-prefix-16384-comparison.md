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

## Repeat on the installed singleton dependency-barrier change

The default package from `tidefs/tidefs@61ff3b53` repeated the stock
16,384-file comparison on Linux 6.8/ext4 with the same input and settings.
All six runs matched all 17,314 paths, attributes, 88,510,127 file bytes,
and five symlink targets on both passes. Each TideFS run acknowledged
16,384 file and 926 directory `fsync`s before the immediate owner kill
(exit 137). OpenZFS 2.2.2 used clean export and import. The stock `tar`
close and recovery boundaries are not equivalent.

| Phase | TideFS median (s) | OpenZFS median (s) |
| --- | ---: | ---: |
| Extract | 90.95 | 1.87 |
| Extract through explicit file and directory `fsync` | 112.88 | 3.07 |
| First list / lstat / byte pass | 5.68 / 3.46 / 17.97 | 4.00 / 1.29 / 24.65 |
| Second list / lstat / byte pass | 4.02 / 2.40 / 15.07 | 3.45 / 0.67 / 2.74 |

TideFS extraction took 49.60, 316.67, and 90.95 seconds. OpenZFS took
1.87, 6.36, and 1.87 seconds. Guest CPU steal through sync ranged from
0.51% to 31.36%; two OpenZFS verification arms saw 25.33% and 30.10%
steal, respectively. These results do not establish a build-to-build
speedup or regression. The full-archive gate stays closed.

A separate six-arm run synced each of 128 regular files before close and
then synced eight directories in each arm. The same file and directory
sync schedule still took a median 4.39 seconds on TideFS and 0.55 seconds
on OpenZFS, including 3.99 and 0.45 seconds inside file `fsync` calls.
Both passes on all six arms matched 135 paths and 631,857 bytes. Median
guest CPU steal was 2.79% and 3.45% respectively. The different reopen
procedures still do not test equivalent failures or physical power loss.

On the exact TideFS package, a lossless trace recorded 266 member `fsync`
and 1,567 `fdatasync` calls, including both selector barriers. For 127 of
128 explicit file `fsync`s, the member took 14 sync calls. A failed
combined dependency writeback, a failed second selector sync, and a
failed Store commit-anchor append after a successful dependency sync each
returned `EIO` and preserved the earlier acknowledged file on a fresh
mount. The prepare and second-selector failures also fenced a subsequent
directory `fsync` and unrelated create.

A stock 1,024-file trace found exactly one member `fdatasync` inside each
file close. These syscalls took 1.420 seconds, of which 1.416 seconds was
inside same-thread ext4 sync calls on the exact member inode. The 1,024
ext4 windows each contained one guest disk flush issue and completion.
The intervals before issue, between issue and completion, and after
completion sum to 0.516, 0.506, and 0.394 seconds, respectively. Journal
starts overlapped 795 of these windows. These are timestamp overlaps on
a guest disk, not a division of physical media time or proof that a
particular journal transaction issued a flush. The two read passes after
owner kill matched all 1,064 paths, 6,195,882 bytes, and one symlink.

Evidence SHA-256:

| Artifact | SHA-256 |
| --- | --- |
| Installed `tidefsctl` | `150b81f05fdeb7d62b34bfec14c06ec99ff5249768d86965f553b828473aba89` |
| Stock 16,384-file comparison log | `6dccf97f1ea7c28cc8ea06a53cbefa18879b5ce5c05f061bc9f36495f4282754` |
| Aligned 128-file comparison log | `e2111a8d46678a1b23f30df20930d96fa26d34f45d6db1f2d3fbef3af4b2ab78` |
| Aligned input archive | `26856cd0992c0554c48b31faa43158e2328b2b69f569c19d3860af302c4db129` |
| Member sync attribution | `f70a0c8278316d241803512258b3ac28cb5975d9f829b0cb186fcf711eb041a3` |
| Lower close trace | `5a576c5e7db3ee121cdad623086a91ad3c5a0c080681ab54b01478535de56c91` |
| Guest disk flush timing | `c89883223d39ba8916fff1ee41eb2355681f3aa3aa2cb485cb086ebb3f6b5144` |
| Dependency prepare fault log | `f3c87d72c435d3c1f953d3605b577b8f39c060efa4a3a132f941136b501cd497` |
| Second selector fault log | `1fbfae6715f7ab8fa7dc08fc6bf97d0efce017af2510a1caa48a01c6ea3eeefd` |
| Store anchor fault log | `df1189caf630c39d06c8b4209c4b95c7d71631cf8f1321fcf97f546c64a70f6a` |
