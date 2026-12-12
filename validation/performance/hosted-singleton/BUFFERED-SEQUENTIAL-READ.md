# Buffered sequential reads still repeat manifest work

A 64 MiB buffered stream on a disposable TideFS singleton missed the
matched OpenZFS throughput and p95 targets in all six pairs. In a separate
trace, each TideFS pass read the same manifest frame 512 times. The next
trial should remove redundant authenticated metadata work before adding
another process handoff.

## Matched mounted result

Each arm used a fresh 512 MiB file-backed singleton on the same nine-vCPU
Linux guest. The fixture generated an incompressible 64 MiB file, synced
the file and directory, exported, and reopened read-only. One reader used
64 sequential 1 MiB `preadv` calls per pass without `O_DIRECT`. TideFS
used its existing buffered route with no hosted-read or experimental
content-unit settings. OpenZFS used 128 KiB records, BLAKE3, and no
compression or deduplication. Both arms disabled atime. The order
alternated across six pairs; all 24 timed passes and two separate traced
passes matched SHA-256, length and EOF. We did not drop host caches.

| Pass after reopen | TideFS MiB/s, median (range) | OpenZFS MiB/s, median (range) | TideFS p95, median | OpenZFS p95, median |
| --- | ---: | ---: | ---: | ---: |
| First | 187.74 (182.27–192.47) | 1,425.88 (1,392.00–1,681.94) | 5.502 ms | 0.791 ms |
| Repeat | 190.44 (188.95–193.31) | 2,397.17 (2,323.19–2,432.22) | 5.345 ms | 0.462 ms |

This is a new bracket on a pinned experimental binary with its hosted
features off. It does not measure a speedup over the older installed
build or establish a current-master baseline. Guest steal measured at
most 3.34% by coarse CPU ticks.

## What the trace supports

Each pass issued 4,096 successful `pread64` calls on the exact member
and received 75.23 MiB. The same 20,660-byte range and adjacent 96-byte
header each appeared 512 times. This matches the manifest frame sizes
and repetition in the earlier sequential-read attribution. The same
493-byte range appeared 1,024 times, consistent with the two manifest
receipt reads around each fetch. The trace also counted 512 distinct
131,244-byte body reads. These are syscall counts and returned bytes,
not physical media traffic or CPU-time attribution.

The earlier [single-hop worker trial](HOSTED-WORKER-READ.md) kept the
owner's manifest and chunk checks. Worker-side raw verification improved
its two-client result but still lost to native TideFS and OpenZFS. Giving
the existing transfer worker sole responsibility for authenticating its
own output would change the integrity boundary; a sealed output and
matching return tuple alone would not bind the reported digest to its
bytes. Keep the independent digest check.

## Next acceptance cut

Test reuse of a bounded, authenticated metadata entry on the normal
buffered route. Start with one selected view and no on-media format
change. Charge the retained bytes, bind the entry to the exact selected
file and manifest identity, and keep retention separate from the member
lease for each chunk. Never treat a miss as a hole or EOF. Keep the
payload checks. Establish the invalidation and error contract before
extending the scope to writable mounts: a new view, changed file,
retirement, or a failed verification must not turn old bytes into a
successful read. Scrub must still check media independently of what the
reader retains.

Test exact reads and reopen plus eviction and damaged metadata. Count
which member calls go away, then compare clean throughput and p95 against
the unchanged build and OpenZFS. A lower call count alone is not a pass.
The [bounded mapping-leaf design](../../../docs/design/foreground-storage-redesign.md#reuse-one-authenticated-mapping-leaf-for-adjacent-reads)
is the longer-term option for files whose complete manifest exceeds the
retention budget.

| Item | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `74f24d0f99a26faa09fdfed1bf2eceb244637e5f` |
| Buffered fixture | `bcbe9fa5e4656ef78f5be51c92b4c2a8ea67df28` |
| TideFS CLI binary | `5980cd288f7ddf277299593672e67d62ea1df0aa253515dd4f70be65d432da87` |
| Timing and trace summary rows | `ee1d19b30f09dba54d4f3baea81b423154fa81dc7c0b48b8767b80f72fc12a27` |
| Member trace | `19fd9bc97c29e3c7326e1670c61cc4d5e937f75aa44d537eedab670b7a3f1cc0` |
| Runner log | `df80ed25743f6895996f60e496abe6d4ceb10351751927db0ef271c974c5a2f0` |
| Linux | `7.0.0-44-generic` |
| OpenZFS tools / module | `2.2.2-0ubuntu9.5` / `2.4.1-1ubuntu5.1` |
