# Hosted transfers at the ordinary coalesced append boundary

A private trial moved the coalesced data-prefix transfer of a mounted
`fsync()` to a separate host write worker. The Pool owner still held its
existing serialization boundary and waited for the worker. It kept the
original tail check, member barrier, strict readback and root publication.
The worker did not issue a second durability barrier.

The trial covered a managed Linux root on one plain development file. It
used the owner's existing contiguous append bytes, including the stop
header. The owner copied those bytes into a sealed memory file. The worker
used `splice` through a kernel pipe, without a second userspace payload
buffer. The import lock followed the member descriptor, so a dropped owner
could not make an in-flight range available for takeover. The worker had no
root selection authority. No on-disk format changed.

## Mounted results

| Case | Observed outcome |
| --- | --- |
| 128 KiB buffered write followed by `fsync()` | The host worker performed three transfers to the exact member without issuing `fsync` or `fdatasync` on it. Export and read-only reopen returned the exact payload. |
| `EIO` injected into the second worker-to-member transfer | One transfer had succeeded. The original `fsync()` and its retry returned `EIO`, and the owner withheld label export. Read-only reopen recovered the exact empty predecessor without changing the member. |

These rows establish routing and the partial-transfer refusal on that path.
They do not establish parallel same-mount progress, shared write capacity
under two active Pool owners, power-loss recovery, or performance. The
worker transfer is still synchronous from the owner's perspective. The next
slice must reserve the prefix across a nonblocking handoff and allow
independent foreground progress without letting another publisher advance
its frontier. Keep the runtime on `experiment/host-foreground-write`.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime source | `280c239ffb9c1174517a79fabf1652b9e9586057` |
| Mounted fixture | `b5c3ec0f0b715a1c8d25232e89f0d721a3503d42` |
| Linux CLI | `fac30343e493c6bb16f72d631dfff57ef273af12e05042872e16912a727ab287` |
| Linux writer | `6c248f312fe0813e3f34ca1e433fae10f132b3eec73976d644133ecf6804c2b9` |
| Success and fault log | `891ae3f154f9c885bbac3ff219dcf53d72a6af6def3754a761beafa19594f619` |
