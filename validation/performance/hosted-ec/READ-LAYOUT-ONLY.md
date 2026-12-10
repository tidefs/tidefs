# Hosted file reads: finish a range without a chunk

On healthy read-only 2+1 imports, the preceding candidate fetched and
verified the manifest on the host read lane, then fell back to the Pool
owner for a fully sparse range. The new candidate checks the requested
range against the verified layout plus current inode. If the manifest
names no materialized chunks in that range, it returns zeros up to EOF.
If the range contains any materialized chunk, it follows the existing
chunk read path. Inline data uses the existing checked range reader after
layout verification. The [Rocq model](../../../proofs/local-root/HostedLayoutOnly.v)
checks the EOF bound and the sparse result under those preconditions.

## Disposable Linux FUSE

The fixture used ordinary mounted `pwrite` and `fsync` to put a 1 KiB tail
at 128 KiB, then reopened the Pool read-only. For a 4 KiB read in the hole,
the baseline read the exact manifest shard once in the provider and again
in the owner. The candidate read it once in the provider with no owner
reread or chunk submission. A same-mount read and a separate Pool both
finished while that manifest read was held. A damaged manifest returned
`EIO`, not zeros. A mixed hole/data read, an EOF read, clean retry and both
cold reopens returned exact bytes. Dense-tail, FIFO and writable EC overlap
regressions passed. The inline check was a focused Linux test of the actual
layout decoder and range routine, not a mounted inline writer test.

## Matched sparse comparison

Three alternating runs per role with four clients, each reading sixteen
4 KiB hole ranges per pass on fresh 2+1 or RAIDZ1 pools. Both passes and
subsequent whole-file verification were exact. Median throughput in MiB/s:

| Role | First read | Warm read |
| --- | ---: | ---: |
| Baseline | 0.525 | 0.526 |
| Candidate | 0.774 | 1.215 |
| OpenZFS RAIDZ1 | 4.700 | 3.930 |

Write CPU steal was 32.0–37.6%. Candidate first reads ranged from 0.556
to 4.650 MiB/s, and warm reads from 0.280 to 1.797 MiB/s. Removing the
physical reread is repeatable in the fault fixture; these timings do not
qualify a general throughput gain or OpenZFS parity. The runtime remains
private. This change does not qualify writable or degraded imports or
attached datasets.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `4b06a2c4b2959cbb8554b255b6dcebd1b1b201e4` |
| Runtime | `86a56df8e7b3f3b45bb091f0f7ac89d9376a74d7` |
| FUSE and inline tests | `18c5bb7e1eddf074b41b64483585fadc4a63cbde` |
| Sparse comparison runner | `d67398c7f3ad0cfded277e76e54f1f5b8835b2eb` |
| Candidate CLI | `afa648396145d8e810629f4419d5b13400cc4942748110af92305179d107ab9a` |
| Baseline hold | `9d235075b7a79315471d478a985a4eaf80966ed8a60ead9bed0dac1603c0cfb9` |
| Candidate hold | `db50aa22d8d159fecaaadb6a73d54de81204ff23ddeeb23749dce119e0f346df` |
| Candidate damage | `8bfd3b5b8a85922a06cdb1034ce4dfc467518469d7954af0648ebb1b8f85b80c` |
| Inline check | `34b13d127e305077e7587209cb5274fd19e41034c9acdb4fc01918a9977288bd` |
| Matched sparse comparison | `e88a3ad3709026c5f78c5460c3a15888916cf0f9a701f83e8b089aed865bdd4d` |
