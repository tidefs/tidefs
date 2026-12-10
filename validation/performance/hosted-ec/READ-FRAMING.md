# Hosted file reads: move the payload header off the owner

An admitted hosted read fetched every raw payload record header synchronously
before posting the rest of the record to the provider. A slow header read
could keep the same FUSE session from dispatching unrelated reads.

The private candidate posts one range per record, including the header. It
sizes the range from the pinned index and the largest supported framing
overhead, checks the range against the member boundary and byte budget, and
verifies the fetched header's identity and length before decoding. The
[Rocq model](../../../proofs/local-root/HostedReadFraming.v) checks the range
and charge inequalities. A regular validated format fallback remains for
transformed data. Manifest reads and receipt selection still do I/O on the
owner, and receipt rereads still run on completion. No on-media encoding
or placement rule changed.

## Mounted progress and integrity

On disposable Linux FUSE 2+1 media, the fixture held the exact header of
one shard of a committed 1 KiB file tail. In the baseline, the owner was
held at the 96-byte header read: a file in a second Pool finished through
the host read provider but an unrelated file on the same mount waited.
In the candidate the provider was held at the full record starting at the
same header. Both unrelated reads completed through the provider before
release, and both Pools reopened byte-exact.

Corrupting the header in the provider's response returned `EIO` without
returning bytes. A clean retry and both reopens were exact. The singleton
tail, EC shard corruption, FIFO pressure, interrupted queued read, and
owner loss with physical reads still held also passed. This does not
qualify transformed, degraded or writeback-cache mounts.

## Ordinary mounted comparison

Three alternating four-client runs per role verified both 2 MiB read passes
on the [same workload](RESULT.md). Throughput medians in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.315 | 3.895 | 94.210 |
| Candidate | 0.277 | 6.383 | 8.286 |
| OpenZFS RAIDZ1 | 3.153 | 198.150 | 390.647 |

Write CPU steal was 33.5–44.0%. The baseline warm runs ranged from 5.289
to 125.194 MiB/s, and the candidate from 7.382 to 38.448 MiB/s. The mixed
results and variation do not qualify a throughput improvement or isolate
a regression. The runtime remains private.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `72360211d21dcdfda71a33fdf1801efbe9b31b47` |
| Runtime | `d1da5a42a379161f315a6c6c9e78ee57c8d97606` |
| Fixture | `f9662d1a2a833d4b55eb730e6ee7b9bd69b9007f` |
| Candidate CLI | `a25d0afe03a137166020b36da980ab31d2339747d6f3f4a3832f3e85153e0eba` |
| Baseline hold | `2cd3498110ab3311fb12480aa8ab1113fb31416b04ee92984ddcab85162683c8` |
| Candidate hold | `4a19ade8d422a9fc569576a5be03bdf7d0d133a434b48872e655006ddab3c43e` |
| Header damage | `d5895044e1e44da8dfe75777b65f1e74153dacb0fd6ebbcd56ab303e5ee6c7ef` |
| Ordinary comparison | `65f0dc9233e13042b5cb017d6f5182d262463e1cbd3bf2022618ba314e14d71f` |

The [receipt follow-up](READ-RECEIPTS.md) moves the completion reread
onto the same lane. Initial receipt selection remains unchanged.
