# Direct ingest writes one payload batch

The ordinary singleton FUSE path does not copy a staged user payload to
another location at selection in this workload. In each of two traced
runs, a single 16,880,609-byte positioned write covered all 128 final
chunk bodies. One later positioned read covered exactly that range.
The 16 MiB of input accounted for all but 103,393 bytes of the batch.
The remaining I/O included smaller reads, writes, and barriers; the
payload batch does not replace them.

For each cut, the fixture confirmed that none of the input chunks were
present before writing. It killed the FUSE owner after file `fsync`
returned and before closing the descriptor. It joined the exact chunk
bytes and frame offsets on the member to the successful write and read
ranges. It found one matching raw frame for each chunk, all under the
same content version. Fresh read-only mount returned the exact file and
the unchanged guard file without an intervening export. These are owner
cuts, not physical power cuts. The trace measures calls at the member
file boundary, not device-internal write amplification.

## Clean comparison

Both arms used fresh 512 MiB file-backed members on the same Linux
7.0.0-44 guest. Each ran 128 sequential 128 KiB buffered writes of
deterministic distinct data into an empty file, then explicit `fsync`,
close, export, and read-only reimport. OpenZFS used `sync=standard`,
SHA-256 checksums, 128 KiB records, and no compression, deduplication,
or atime updates. The TideFS arm used the ordinary mount with checksums
and no optional staging. All six untraced runs verified exact bytes.

| Metric | TideFS FUSE | OpenZFS |
| --- | ---: | ---: |
| Time through `fsync`, individual runs (s) | 2.743 / 2.641 / 4.042 | 0.452 / 0.697 / 0.499 |
| Time through `fsync`, median (s) | 2.743 | 0.499 |
| Throughput through `fsync`, median (MiB/s) | 5.83 | 32.10 |
| Buffered write p95, median (ms) | 77.757 | 0.586 |
| `fsync` alone, median (ms) | 1,043.282 | 41.603 |
| Time through export, median (s) | 4.265 | 0.767 |

Variation exceeds the 5% acceptance limit. The comparison misses the
target; it cannot isolate the cause of the gap. Do not compare traced
times with the clean runs, or use these results to remove verification,
qualify a topology, or claim Ceph parity.

| Artifact | Revision or SHA-256 |
| --- | --- |
| TideFS CLI source | `tidefs/tidefs@991a547cf` plus the exact Rust changes landed in `tidefs/tidefs@661af3e1b` |
| CLI | `fddf4db3da3d72971ace6799a67dd04b6112e8f8e585d0c4ce0beb1d37091ada` |
| Fixture | `06009fbc0c2e90b26b32f119709dd04617fde6bf470de6acbcc02e73a915fb71` |
| Clean and cut log | `68d77cdce8aa185f29cb8951f09afe7b6c0df05969c2e329aea331545c0c0b33` |
| Trace-to-frame join log | `796b5ba48275d41945b238a0f36a5757ca26be88253441c7db3d80bd268cc9d4` |
| OpenZFS | Userspace `2.2.2-0ubuntu9.5`, module `2.4.1-1ubuntu5.1` |
