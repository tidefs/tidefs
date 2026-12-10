# Shared provider progress at a held body barrier

One host I/O provider served two independently owned Linux FUSE Pools. With
one of two write workers held in a body barrier, an ordinary write to a
second file on the same mount reached a disjoint member range and completed
readback. A writer on the peer Pool completed `fsync` through the same
provider. With one write worker, both writes waited while the provider's
separate read worker returned exact peer bytes.

This used the older private hosted runtime, not a port to current `master`.
The [native control](NATIVE-BODY-WAIT.md) parked the first file inside its
inline `fsync` and could not take the other same-mount requests at all.
The hosted trial parks that file's WRITE earlier, while awaiting its stable
body. These are comparable causal tests of dispatch and durability, not an
equal-timing benchmark or a claim that the native `fsync` was detached.

## What the fixture checked

Both mounted raw singletons used fresh 512 MiB files. On A's member, the
probe matched A's unique 64 KiB payload in the provider's positioned write
and held the subsequent real `fdatasync` on that same worker and member.
A's write had not replied. Each other writer opened its file **after** the
hold began and used buffered I/O, not `O_DIRECT`. With spare write capacity,
B's buffered WRITE returned; the test captured its provider write and
write-lane readback, found all B's bytes at that offset, and checked that
A and B's physically written ranges did not overlap. The peer writer
reached its own member through the same provider and completed `fsync`.
The peer read used a direct handle after a clean remount to force the read
and verified the result plus a payload marker on the provider's
read worker.

| Test | While A is held | Exact read-only recovery after owner loss |
| --- | --- | --- |
| Two write workers, then release | B and the peer make body progress; the peer syncs. After A's release, both same-mount writers sync and close. | A, B and peer each have their new bytes. |
| One write worker, then release | Neither new writer reaches its member or replies while held; the peer read returns exact bytes. After release both write and sync. | A, B and peer each have their new bytes. |
| Cut before same-mount selection | B's body and the peer sync complete; both same-mount selector copies remain unchanged. | A and B have their empty predecessors; the peer retains its acknowledged bytes. |
| Cut after B's selection | B completes `fsync` and close while A's WRITE still has not replied; both same-mount selector copies agree at exactly one successor. | B and the peer retain their acknowledged bytes; A is still empty. |

In both cut rows, a read-only takeover after the original owner died was
refused for in-flight delegated I/O. It succeeded after the provider was
killed and replaced. A never returned WRITE success; B's buffered WRITE
in the preselection cut did not become a successful `fsync`. Both Pools
were killed without an export flush before validation. Reopen compared
all expected file and guard bytes twice. On this file-backed setup, B's
sync may flush A's earlier physical writes too; absence from the selected
root, not an assumption about cache eviction, explained A's recovery.
These are owner/provider process cuts, not tests of power loss, partial
selector copies or writable allocator readmission. The one-worker row
tests the active shared worker bound, not all queued bytes or fairness.
No code or performance change shipped.

## Port boundary

Carry the independently allocated body and its terminal completion, not
a mutable Store reference, into the shared write lane. Treat a verified
body as eligible for selection, not as the selection itself. Keep the
current exact raw span, receipt selection, and accounting algorithms on
the owner side; the old branch does not merge cleanly at those boundaries.
Replay must ignore a durable body unless the selected dependency graph
names it, while credit and import custody stay held until delegated I/O
is terminal. Repeat this fixture once the current carrier can issue one
body through that contract; retest both selector-copy cuts, writable
recovery and matched OpenZFS before enabling a product route.

## Reproduction pins

Run `hosted_body_hold.py <cli> <provider> release|one|cut|select <output>`
at the fixture revision in disposable Linux with a fresh private tmpfs
at `/run/tidefs`. The retained rows use the same binary and provider; only
`one` reduces write width. The first cut fixture left a child waiting for
its next command; the retained fixture exercises all four rows again.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `fcc5b8f43da503f7272c59381cd0a54efc2a3e07` |
| Fixture | `7003be8d32b51c1f10fcf117eb75c294c25459fe` |
| CLI | `b1e4836566f2202305a9bedd224106c6ab9b36159be591382246c094a2e12217` |
| Provider | `82f8ae0d591a52ba317bb6b7a4776fdcda7f694017f41fc9c6e6d248949fd71f` |
| Retained log manifest | `f24b309eae2b231804d8f5bb8ca695bc5aa1887a9ce89ef7a20ab1d57417c361` |
