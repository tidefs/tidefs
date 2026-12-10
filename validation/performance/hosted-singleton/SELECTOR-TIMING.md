# Singleton full `fsync`: matched selector timing

**The initial selector continuation failed the ordinary four-client workload.** All
four attempts returned `EAGAIN` from an existing file's writable `open()`.
There is no four-client candidate throughput or tail latency to compare with
OpenZFS. The continuation remains a private opt-in. The [held-selector
result](HOST-SELECTOR-PAIR.md#queued-mounted-barriers) qualifies disjoint media
and dispatch progress, not the whole application workload.

The [follow-up below](#after-separating-handle-registration) removes this
refusal, but does not pass the performance gate.

## Workload and controls

On the same disposable Linux 6.8.0-147 VM, each row got a new 512 MiB
preallocated file-backed member on ext4. The workload used sixteen durable,
precreated empty files. Each operation opened an existing file `r+b`, wrote
64 KiB of deterministic bytes, called full `fsync`, and closed it. The timed
wall includes a final directory `fsync`. Both filesystems reopened read-only
and compared all 1 MiB byte for byte twice on every completed row. Payload
SHA-256: `7ab6423c0b9553c71343b11681262714b2377665ea10cad38701101019db414b`.
Opening inside each operation is intentional; preopening or retrying would
hide this failure.

Both TideFS arms ran the same CLI and two host read plus two host write
workers, detached body admission, busy file barrier handoff, plain 64 KiB
chunks and `noatime`. Only `selector` enabled the selector continuation.
OpenZFS userspace and module were both `2.2.2-0ubuntu9.5`, with ashift=12,
64 KiB records, BLAKE3, standard sync and cache flushing enabled, and atime,
compression and dedup off. No aggregate CPU, disk counters, or application
stage measurements below are taken as direct attribution of a specific owner
lock or syscall. Host CPU steal and throughput variation invalidate a
throughput acceptance claim even for the completed roles.

| Four clients, untraced | Exact runs | Median MiB/s (range) | Median operation p95 | Guest steal, write window |
| --- | ---: | ---: | ---: | ---: |
| TideFS, continuation on | 0/3 | — | — | — |
| TideFS, continuation off | 3/3 | 0.158 (0.157–0.218) | 2,235 ms | 34.8–35.9% |
| OpenZFS | 3/3 | 4.077 (3.325–5.505) | 125 ms | 35.5–40.2% |

Traced four-client runs added one more exact continuation-off result and
one more continuation-on `open()` failure. The traced one-client run
completed on both roles; the continuation actually parked all 16 selectors.
The on/off rates were 0.108/0.111 MiB/s and operation p95 1,010/1,244 ms.
Those single traced samples are route evidence, not an accepted speedup.

For the completed four-client runs, the median per-run stage p95s in
open/WRITE/`fsync`/close order were 665/1,169/815/367 ms with continuation off
and 11/2/124/<1 ms on OpenZFS. Median terminal directory drain was 5.7 ms and
0.1 ms respectively. Stage percentiles are not additive. The comparison
shows that removing only a final directory drain cannot close the gap, and
that `fsync` latency alone misses a large part of the TideFS workload.

The failure trace shows a parked selector and ordinary `O_RDWR` opens
refused with errno 11. The pinned VFS implementation routes writable opens
through `ensure_mutation_allowed`, which rejects any open while metadata
publication is pending, even without `O_TRUNC`. The next qualification must
separate a handle-only open from a mutating operation; retain read-only,
repair, lease-loss and reopen checks, keep truncation ordered, and repeat
this exact workload. Do not make a throughput claim from fewer errors or
replace the failed rows with a preopened-handle run.

## Reproduction and evidence

`compare.py` expects the pinned CLI/provider and extracted OpenZFS tree;
run only inside a private mount namespace with fresh tmpfs over `/run/tidefs`
and no imported ZFS pools. The guest was verified to have no imported ZFS
Pool or comparison scratch tree after the bracket. `--routing` enables
owner diagnostics separately from the timing rows. Each failed row reports
the application stage and errno; it does not fabricate partial throughput.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `c41d1c1ed46f3f36a1f57f3c9f828e3e0ed13417` |
| CLI | `e96a2909154e6f3f85de052db69fff3d116b1d5d34c2644c0c0f8ceb1055f765` |
| Provider | `11ea90db734929971edfb3a1820fc073f3692054978da70742905977320b5e9f` |
| Runner source | `e5e76585c130b6f40cdb1a34422a469d37fd0e77` |
| Traced four-client failure | `b69be5ed23d566b43b06cbd4e5db5d1b72d4173cc7d8016081a3661b385cc247` |
| Traced one-client route witness | `c820b6e24a79854f9ede21cb8ff59d53ba919e41ff061e4a6afee32489f4c246` |

Untraced run order and artifact digests (the separate traced runs came first):

| Role | Outcome | SHA-256 |
| --- | --- | --- |
| Selector | `open` EAGAIN | `ba5f1ee466dbed03584c960311236fdf103d86697e056fb0078dc28ae0618cf5` |
| Detached | Exact | `bd62350c59809d1a006ed4819851a82027d9872ea611b47e13ae40a66554fb40` |
| OpenZFS | Exact | `6e1fc717116ae2928c6f8392cff0d454775a3d533b2ed6d8001edd3e99d264f8` |
| Detached | Exact | `f22cd6314b7339c32d831a3dde7eb5596a09382d03b56dd885a3070b1b8270d7` |
| OpenZFS | Exact | `565d0172146a1ac5869ecaa9afda383d534343c6f8142102b8a17d8004b8ddd7` |
| Selector | `open` EAGAIN | `8dff709b65e03c5910be88d364a6fdbf4351797df9039570d8383530180ad983` |
| OpenZFS | Exact | `f1e7501fc098ccdbc75e0e277fd90838608d06bb2a756bcced630f9b953a7b00` |
| Selector | `open` EAGAIN | `2dd3eb8c4a49b7df184523b830473239e24c1de8615b6cd1eb63c8fe2c607b47` |
| Detached | Exact | `efe45fb7b169249fd8afe0448bd986008e82ac52f0383fdc993c97af06715e1d` |

## After separating handle registration

The candidate changes only nontruncating writable `open()` on an existing
inode. It still checks reopen, replicated-repair and external writer-lease
authority; the original read-only and permission checks still run.
Truncation and actual mutation keep the publication gate. The [Rocq
model](../../../proofs/local-root/MountedSelectorWritableOpen.v) covers this
admission distinction, not Linux or storage behavior.

The predecessor CLI refused a fresh `O_RDWR` open with `EAGAIN` during a
held selector. The new CLI registered the fresh handle; its ordinary 64 KiB
WRITE reached the same member, completed stable write and readback, and
waited before appending its receipt or replying. `O_TRUNC` on a separate
nonempty file returned `EAGAIN`; its size and both selector copies were
unchanged during the hold. After release both files synced, and killing
the owner without an export flush recovered both files and the guard
exactly. In the loss arm, before the first copy, new writable `open()` and
a queued `fsync` returned `EIO`; the unselected files reopened empty and
the peer Pool's acknowledged bytes were exact. The second-copy owner-cut
control also passed. This does not qualify a new strict data read during
selection: an early fixture hit `EIO` on a fresh guard read, so the final
fixture checks size at the hold and guard bytes at cold reopen. Likewise,
an early clean-export attempt returned busy; the final fixture uses an
intentional owner cut, not a clean-export claim.

The unchanged workload above ran with real `r+b` opens inside each timed
operation and no retries. There were three exact untraced rows per role.
The separately traced selector-on run completed too: 16 WRITE ingress
records, nine parked selectors, 24 parked file barriers, and seven bodies
that reached stable media while a selector was pending. These counters
identify routes; they do not measure where time was spent.

| Four clients, untraced | Exact runs | Median MiB/s (range) | Median operation p95 | Guest steal, write window |
| --- | ---: | ---: | ---: | ---: |
| TideFS, continuation on | 3/3 | 0.200 (0.187–0.281) | 1,711 ms | 34.5–40.5% |
| TideFS, continuation off | 3/3 | 0.225 (0.203–0.239) | 1,624 ms | 34.4–40.1% |
| OpenZFS | 3/3 | 6.235 (3.568–12.072) | 49 ms | 38.5–44.2% |

Median per-run stage p95s in open/WRITE/`fsync`/close order were
410/870/676/610 ms with the continuation on, 619/909/638/119 ms with it
off, and <1/2/48/2 ms on OpenZFS. Median terminal directory drain was
6.2/5.0/<1 ms respectively. The stage percentiles are not additive. The
repeat clears writable-open completion, not the throughput or tail-latency
acceptance gate. Guest variability does not establish a causal close
regression. Attribute the real close and WRITE waits before changing
scheduling; do not infer a production speedup from the held-selector test.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Candidate runtime source | `497a2e4b278a4c85f04aa2247e77adeeda7b0d8c` |
| Candidate CLI | `a5aa113e688b2e1058d2a265a9b241fe9a23f631ccb5401afcda2774c2981a26` |
| Candidate provider | `dbb569cdc57b31a246c63b9a6cfd28a1b21178394d54f88dfacf7ffe085d9380` |
| Final mounted fixture | `0f49b27a58b8696687c88b72c6f6ab037a2d41da` |
| Prior open refusal | `45259b357c1e37ba271d629dea9410641aadb08e88ab1d8a33fa4eb265da9c9e` |
| Late handle release | `2a16ff947464fb89966216e7dd9035e654e837e53af44a71a1742ef16a3d9ccb` |
| Late handle provider loss | `4efbe9f788c017c88d8fdb5e67a262b307f4ccc32173f4087cfde010f2658a78` |
| Second-copy cut | `9219cf5f122d6d18c49f65269b9df5a9052631e4bbbba6bd8c46ec6ba4e456c5` |
| Traced selector-on workload | `b42667feb6e77d92b1653875cc636ae9d3cfdb5b3a69146df2e0d2408d62a6ef` |

Untraced run order was selector/off/ZFS, off/ZFS/selector,
ZFS/selector/off. Digests in that order:

```text
3536039342c83db073c135ee2184e890e0e9184ea51ba5fba11f1cbdf4671903
89032ddb48953dd70558267890b8c50c729761616f962a7a78d8d4d3b3a1c8db
0e75879a742471ef57d9b307c66a233118551c3ca8ddfd95800440fde126ea43
6ca7020cfc020375fab18eb3ccad48cf4f5856e16060dd7a34409a3e15b0650e
a4afe19aae53cbc6c74cedb8f991a0a917c66b804797c1fa024cb66ff51e22c5
e4bfe318880c728ab2d5d36bd47f4a254c7605a9259b93f0b96021def5cb5ce2
84cc5689d4a2f43be568a8d09d6f127200f5a9643b342e08aaf1076686757917
349aa91aeae6c88a66dd5735cfb74a8fe8563f58d4153864ae2c128a3a041ea8
6a8a81d47f27d20f7afbf3cef4773daec47f04bd06cae0d3793868612663efac
```
