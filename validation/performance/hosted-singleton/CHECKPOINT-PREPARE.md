# A bounded checkpoint record batch can wait outside the FUSE owner

An ordinary 64 KiB write on the same mount reached stable media while the
shared write service was holding a separate checkpoint's record batch.
The owner had not issued the selector. The second write did not publish
its receipt or reply before the hold was released.

This is the checkpoint batch **after** the [earlier Store dependency
stall](DEPENDENCY-HOLD.md) and **before** the [selector
pair](HOST-SELECTOR-PAIR.md). The earlier Store drain still runs under the
owner. This experiment does not remove any persistence barrier or change
the media format.

## What the candidate moves

On the qualified quiet raw singleton path, the owner stages one contiguous
batch containing the canonical checkpoint record, its receipt record, and
the terminating header. The existing bounded host write lane writes the
immutable batch, calls `fdatasync`, and reads it back. While waiting, the
continuation owns the existing append exclusion, not the dispatcher or
Pool mutex. A disjoint body can use the existing bounded body admission;
it cannot publish a receipt through the reserved frontier.

The owner checks the live member and append ticket, exact span and record
frontier, predecessor choice, and readback before posting the selector.
Even after prepare completes, the file reply waits for selector completion
and the existing commit tail and final `fsync` work. Span changes or selector
repair are not eligible. The [Rocq model](../../../proofs/local-root/HostedCheckpointPrepare.v)
checks the prepare-to-selection predicate and that neither pending prepare
nor pending selection can acknowledge. It does not model kernel or media
ordering, nor the final Store work.

## Mounted controls

On disposable Linux, the fixture held the actual member write for the
checkpoint batch, matched the worker's offset and size to the queued
prepare, and observed selector writes separately at the real selector
slots. Both copies stayed on the predecessor while held. A fresh O_RDWR
open and 64 KiB write on the same mount reached FUSE and completed the body
barrier and readback. `O_TRUNC` on the guard was refused. A second Pool
using the same provider completed `fsync` during the hold.

| Ending | Observed result |
| --- | --- |
| Release | The shared worker attempted selector I/O only after the hold. A and B completed explicit `fsync`. Both files and the guard reopened exact after owner kill, without export supplying durability. |
| Kill owner while prepare is held | Takeover was refused until the held provider died. Neither new file replayed; both selector copies, the guard and the peer's acknowledged bytes were exact after reopen. |
| Kill provider while prepare is held | A's `fsync` and retry returned `EIO`; a fresh writable open was fenced. No selector write started. The exact predecessor and acknowledged peer bytes survived reopen. |

An earlier fixture misread the FUSE 'selector parked' diagnostic as proof
of selector submission. That label covers the whole continuation. The
final fixture checked the provider's actual selector write instead. These
are process cuts, not power cuts.

## Cut after only the first file sync returns

The fixture repeats the ordinary Linux FUSE scenario above. It holds A's
checkpoint record batch at the shared host write worker. B submits its
ordinary 64 KiB write on the same mount. The worker completes the body
barrier and readback while both selector copies still name the predecessor.
Neither A's `fsync` nor B's `write` has returned. A second Pool using the
same worker service writes and syncs during the hold.

| Owner cut | Exact files on fresh read-only import |
| --- | --- |
| Before releasing A's checkpoint | A and B empty; guard unchanged |
| After A's `fsync` and B's `write` returned, before B's `fsync` | A new, B empty; guard unchanged |
| After explicitly syncing both files | A and B new; guard unchanged |

In the middle row, both normal selector copies agreed on one successor and
stayed unchanged across the cut. The test kept B's descriptor open. It did
not send B's `fsync`, a directory sync, or an export before killing the
owner. Both repetitions checked the recovered files and guard twice. The
separate Pool recovered its acknowledged data in each row. These are
process cuts on the existing private runtime, not a power-loss test or
an acceptance test for a new in-memory successor buffer. They do not
qualify the performance or adoption of this carrier.

Build the two binaries from the fixture's parent using
`cargo build --release --locked -p tidefsctl --bin tidefsctl
-p tidefs-local-object-store --bin tidefs-host-io`. Use the fixture revision
below and the `detached-file-mounted-selector-prepare-first-ack` scenario
in a private mount namespace with a private `/run/tidefs` tmpfs. Point
`QA_SCRATCH` at disposable mounted storage.

| Input | Revision or SHA-256 |
| --- | --- |
| Runtime source | `b7704e6710393a53420e122dbfcdf996352409e0` |
| Fixture on `validate/first-publication-cut` | `4bff9d089a9c3fd0108e6088047f2702b4d0acb2` |
| Release CLI | `99a6f62eb80df35649754d01ad429ed104bc14883548a307b990faefa61e32d8` |
| Shared I/O provider | `1e359723974e8b9d6b9d36a6990aa48e4df9c54e0e7cfe51d7a106943a5ec5c4` |
| Qualified run log | `5e5c85305a6f50b7f5c04f0c37e763d2979baa66ab1a5affb4719d9741ade3c2` |

## Matched performance

The existing four-client workload used 16 precreated files on a fresh
preallocated raw member: ordinary open, 64 KiB WRITE, full `fsync`, and
close, then a directory sync and two exact reads after read-only reopen.
Both TideFS roles used the same binary and enabled clean `FLUSH`; only
checkpoint prepare differed. The reference was OpenZFS 2.2.2.

| Role | Exact runs | Median MiB/s | Median file p95 |
| --- | ---: | ---: | ---: |
| Hosted prepare on | 3/3 | 0.206 | 2,152 ms |
| Hosted prepare off | 3/3 | 0.158 | 2,449 ms |
| OpenZFS | 3/3 | 5.685 | 69 ms |

Two separate diagnostic rows also reopened exact: the enabled run posted
nine prepare continuations, the disabled run none. The timed samples were
variable (32–38% guest steal) and do not establish a causal overall speedup.
The OpenZFS gate stays open, so the runtime remains private.

## Reproduction pins

Run `validation/host-foreground-io/run.py` at the pinned hold fixture with
`detached-file-mounted-selector-prepare-release`, `-prepare-cut`, and
`-prepare-provider-loss` (each with the full `detached-file-mounted-selector`
prefix). Use the private namespace and binaries below. For comparison use
`compare.py` at the bracket pin, `selector 4 --clean-flush`, with
`TIDEFS_TEST_DEFER_CHECKPOINT_PREPARE=1` only for the enabled role. Use
`zfs 4` for the reference. No operator data or installed binary was used.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime | `1de24537d508ba5235421d6dd65a6dc9edbe20be` |
| Hold fixture | `b7704e6710393a53420e122dbfcdf996352409e0` |
| Matched workload | `5a8efad84` |
| CLI | `93196c487e4fe63ffc8cf544736253bbeaff34df940cff42e857d555a1a3f40f` |
| Provider | `b5884a10956613220f3f5b84ce61d3346f69c0744aae1572aa6985487b2492de` |
| Retained log manifest | `3dde39683732cd726657167e44d70d4fd36e9ec4506880cfc5cb13d8cf49930c` |
