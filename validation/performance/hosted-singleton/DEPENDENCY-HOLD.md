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

## Existing seal reuse does not cover this drain

The installed singleton path already has an exact-seal reuse rule
(`61ff3b534`): it can reuse the dependency batch's barrier for the initial
Store member sync, but it does not skip the open transaction or anchor.
A private hosted build applied that same rule, capturing the direct
member frontier at the batch sync and rechecking after preparation of
pending Store authority. This is not a new optimization for the installed
path.

| Clients | Hosted build | Selections | Initial dependency-drain member `fsync`s | Reclaim row `fdatasync`s in that drain | All owner member syncs |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 4 | Control | 9 | 9 | 9 | 180 |
| 4 | Reuse rule | 10 | 10 | 10 | 199 |
| 1 | Control | 16 | 16 | 16 | 319 |
| 1 | Reuse rule | 16 | 16 | 16 | 319 |

All rows used the same mounted write/fsync/close fixture with clean
`FLUSH` enabled. All four passed both exact 1 MiB read passes after
read-only reopen. No seal reuse was recorded in either candidate row.
The candidate stacks put the reclaim-row append inside the Store drain,
after the batch's seal and before the held member sync. The append
advanced the record frontier; an earlier seal cannot cover the resulting
frontier. This does not show that the row is the only failed predicate,
or that its own `fdatasync` could replace the member `fsync`. The latter
may also have raw selector repair or span-transition work. The
four-client rows did not have equal selection counts. The one-client
control did, and removed no member syncs. These diagnostic traces do
not establish performance parity or a regression.

The candidate also passed one release and one pre-syscall owner-cut
row. B's WRITE and C's OPEN still entered the owner only after the
same dependency sync returned in the release row. The second Pool
still completed `fsync` while held. The cut kept both selector copies
byte-identical and reopened the exact predecessor without an export
flush. No runtime change landed.

A continuation must distinguish an exact staged authority delta from
its member barrier and from the owner-only accept step. Reserve all
custody before posting; only a terminal success on the same member and
frontier, with the same predecessor and required authority work complete,
permits selection. Preserve reclaim accounting, span transitions, anchor
writes and failed-owner fencing. Start with a raw singleton whose span
and selectors need no repair; reject or retain the serial path for cases
that do not fit. Do not have a worker run the whole mutable Store drain
while holding the Pool guard.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private seal-reuse build | `6fdabd4a4ea0a294c1e076da5dbf222663fbfef7` |
| Candidate CLI | `acc44c023f067b9039abfbccacfc622c4ada37e210788e31135df544463f0eab` |
| Candidate provider | `b373e71924643113e7638b9a4955eec26c2f523013ed1ef40ee2eef465cb2cd5` |
| Hold fixture with candidate ELF pins | `8628230b0830f307b09463467e823627e21941be` |
| Four matched trace log manifest | `fd73d499606975f12cb331244615adaa7049c0bb93c476a191ca26929a6e42bf` |
| Two hold rows log manifest | `33e78f27b80ab9a9f9ade6e9ba309cadf23ced5fd2fd788f893235e29f988812` |
