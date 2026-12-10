# The FUSE owner stalls before it posts the selector

Moving selector I/O off the owner did not keep the mount responsive
during the preceding dependency sync. While that sync was held, an
already-open file's disjoint WRITE and another file's fresh O_RDWR OPEN
were both waiting in the kernel. A second Pool using the same two-read,
two-write worker service completed its ordinary WRITE and `fsync`.

## Isolate the boundary

The fixture reused the Linux binaries from [the owner sync trace](OWNER-SYNC.md).
It ran two raw singleton Pools over fresh preallocated 512 MiB files,
with the same detached data and selector paths enabled. Each owner had
its own FUSE session. The files on the held Pool were precreated and
synced; the guard contained known bytes.

After A's ordinary 64 KiB write returned, its full file `fsync` entered
`finish_canonical_root_dependencies`. The shim held the member `fsync`
right before calling libc. It matched both load-relative PCs: `0x7e3ebd`
in `finish_canonical_root_dependencies` and `0x860955` in
`LocalObjectStore::sync_all_with_replica_policy` (the call through
`sync_member_or_segment`). This was not a hold in the provider or in a
selector copy. Both raw selector copies still matched the predecessor.

B already had a writable descriptor on a different inode. C started a
new writable open on a third inode. Both processes reached
`fuse_simple_request`, but the owner did not read any of their requests
while held. For the release rows, matching the FUSE trace and syscall
stack timestamps also puts B's WRITE and C's OPEN after the held member
sync returned. `SharedPoolDatasetOwner::begin_sync_open_handle` enters
this preparation with the selected owner guard held, from the FUSE
request loop. Neither a faster OPEN handler nor idle host write-worker
capacity can fix a request that the dispatcher has not consumed.

| Ending | Runs | Exact result |
| --- | ---: | --- |
| Release the dependency sync | 2/2 | A, B and C all returned from explicit `fsync`; both copies selected the same successor. All three files and the guard reopened byte-exact after killing the owner. |
| Kill the owner before the dependency sync entered libc | 2/2 | No A `fsync`, B WRITE or C OPEN succeeded. Both selector copies stayed byte-identical to the predecessor. All three files reopened empty, and the guard stayed exact. |

The peer Pool's acknowledged file reopened byte-exact in all four
runs. Neither owner supplied a clean export flush before the first
read-only reopen. This is a process cut, not a power cut, and it does
not establish that the dependency sync is redundant or test every
possible raw recovery state. The earlier [held-selector test](HOST-SELECTOR-PAIR.md)
showed same-mount worker progress at a different, later boundary.

## Next implementation gate

Carry the exact dependency frontier in a bounded continuation and wait
outside the FUSE dispatcher and Pool owner guard. The owner must retain
publication authority. A worker completion alone cannot advance the
frontier or authorize selector issue. Revalidate the predecessor and the
covered dependency set before selecting; preserve dirty objects and
fence on uncertain completion. The first implementation must turn the
pre-selector hold above into observed same-mount progress, not merely
improve the selector hold. Show that a disjoint ordinary write can reach
stable media but cannot acknowledge a dependent `fsync` early. Repeat
the pre-selection and selector-copy recovery cuts, and keep the matched
OpenZFS performance gate.

## Reproduction

Run `dependency_hold.py <pinned-cli> <pinned-provider> release|cut <new-output-dir>`
inside the disposable mount namespace with a private empty tmpfs at
`/run/tidefs`. The script rejects other binary hashes before it arms a
hold. It records FUSE requests, the member sync stack, selector bytes,
kernel wait stacks and owner logs. No TideFS production code is changed.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Runtime source | `041e0c5e4d0da5bc472f604540bcb085f3a62fa8` |
| Hold fixture | `6922b226e551f9d46668ff296d0b24b949e31978` |
| CLI | `eae05464f94745824e898bb0ab72585b0afe8a0868216143464ebf5151e9bbd9` |
| Provider | `aa18372d7502d860bdffd09dd13acbe86ef0727d7199e848e1ce32f9c97b93dc` |
| Four-run retained log manifest | `dfa9fc88130196e5e8c9d3cf7d0ce2ea3451529887472ca43dd5b2794f2c330a` |
