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

## Shared write capacity and owner loss

Two mounted Pool owners used one write service. The fixture held Pool A's
worker just before its first splice to the member. With one worker, Pool B's
`fsync()` waited. With two workers, B reached its own member and synced
before A was released. Both Pools reopened with exact payload and guard
bytes. A's already-open direct read waited in both runs. These are controls
for the next change, not evidence of same-mount progress.

In a separate two-worker run, the fixture killed A's owner after B synced
and before releasing A's worker. A's `fsync()` disconnected. Read-only
import refused takeover and left A's member unchanged. The same worker
then wrote the reserved prefix and dropped its import claim. A reopened
read-only with its empty predecessor and exact guard; B reopened with its
synced payload and exact guard.

The transport now separates submission from polling, but the caller still
waits inside the existing append boundary. That boundary installs
provisional Store index entries before the transfer. Releasing the lock
there would let readers see those entries and would not protect the
frontier against another publisher. The next slice must keep pending
records out of the live index and reserve the exact raw prefix until the
owner collects the result. Power-loss recovery and performance remain
untested for this trial. Keep the runtime on `experiment/host-foreground-write`.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime source | `280c239ffb9c1174517a79fabf1652b9e9586057` |
| Mounted fixture | `b5c3ec0f0b715a1c8d25232e89f0d721a3503d42` |
| Linux CLI | `fac30343e493c6bb16f72d631dfff57ef273af12e05042872e16912a727ab287` |
| Linux writer | `6c248f312fe0813e3f34ca1e433fae10f132b3eec73976d644133ecf6804c2b9` |
| Success and fault log | `891ae3f154f9c885bbac3ff219dcf53d72a6af6def3754a761beafa19594f619` |
| Split transport source | `c625f0b3327895a1db4d2f60d63a0e2b5f3d5b21` |
| Two-Pool fixture | `cb3369456bb3834361b78c0b24303c6feb8e350a` |
| Owner-loss fixture | `eaefa97210d4ce6032a059ac03f82d04ca7eaf13` |
| Linux CLI, split transport | `9690d057e009d9ae24c49f10183c655df7e9e2fc91171f8ff71aeff1ca91d227` |
| Linux writer, held transfer | `db4b5adb44df05e0eb485a133841d88b14c677af43ea19860bb6ffdbe5fab33a` |
| Split transport success and fault log | `f563bd2b6f878eb613764af66729e12bfb0a7429014e7decdf12bbc36d47a288` |
| Two-Pool log | `01d742dc1005d5fc54a7b1f582851809e1c1545d21c2cf0ff87f6388f4766986` |
| Owner-loss log | `ae0740d171bb66f1783c68ea8c08a2e3e00a50c3f5c660a6e89d6e4cb3b4d2ae` |
