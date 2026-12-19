# Optimized mounted write baseline on raw 2+1

Compiling the storage crates with optimizations reduced durable-write
latency. It did not close the gap to RAIDZ1: ordinary FUSE writes still
wait for the single Pool owner during file `fsync`.

## Matched comparison

Use the workload in [Two-grain mounted file drain](TWO-GRAIN-DRAIN.md)
on VM104 (Linux `7.0.0-44-generic`). Eight clients write 1 MiB each through
FUSE and rendezvous before file `fsync`; the main thread syncs the
directory after the clients finish. These are fresh Pools on preallocated
backing files, not direct measurements of independent NVMe members. Clean
export, then import read-only. All nine runs read the exact 8 MiB twice.

Build the unmodified `4fba7798b4` TideFS CLI from verified source with
Rust 1.88, `--locked --release --features
block-volume,data-policy,tidefs-local-object-store/distributed-repair`.
Set `opt-level=2` and codegen units 256/128/128 for local object store,
Pool runtime, and local filesystem respectively. Leave LLVM optimization
passes enabled. This optimized comparison does not represent every
packaging build. Compare with OpenZFS 2.4.1 RAIDZ1, `ashift=12`, 64 KiB
records, BLAKE3, no dedup or compression, and ordinary flushes.

| Role | Durable MiB/s (runs) | Median MiB/s | p95 ms (runs) | Median p95 ms |
| --- | ---: | ---: | ---: | ---: |
| TideFS | 63.78 / 65.40 / 65.83 | 65.40 | 125.10 / 122.16 / 121.26 | 122.16 |
| RAIDZ1 | 775.26 / 670.71 / 893.15 | 775.26 | 10.00 / 11.69 / 8.79 | 10.00 |
| TideFS with tracing | 61.79 / 64.49 / 61.99 | 61.99 | 129.17 / 123.84 / 128.77 | 128.77 |

The TideFS/RAIDZ1 medians differ by 11.9× in throughput and 12.2× in p95,
well beyond the measured variation. The traced rows characterize the
owner and aren't used as performance results. No owner-loss or power-loss
cut ran in this comparison.

## Write-phase measurements

| Median phase | TideFS | RAIDZ1 |
| --- | ---: | ---: |
| First client enters through last application write returns | 20.30 ms | 0.89 ms |
| First file `fsync` enters through last file `fsync` returns | 101.62 ms | 9.30 ms |
| Final directory `fsync` | 0.085 ms | 0.023 ms |

The untraced TideFS owner used 81.52 thread-ms in the timed batch
(`/proc/<pid>/task/*/schedstat`), of which 81.42 thread-ms belonged to
one thread. In the separate traced runs, the three backing descriptors
saw 75 `fdatasync` and 18 `fsync` calls each run, together occupying
38.83–41.25 thread-ms. Those syscall intervals include in-kernel CPU;
they are not additive with owner CPU time or equivalent to device flush
latency. Owner CPU and serial member waits both matter. The earlier
low-memory stock binary used 127.60 thread-ms and spent 144.95 ms in
file `fsync` in the same attribution fixture.

An owner-only 997 Hz sample found BLAKE3 routines among the most frequent
user instructions. It did not establish which calls caused those samples
or which verification stages can share work. The Pool's currently staged
EC payloads go through both the Store's post-barrier frame scan and the
Pool's strict logical reconstruction. That is a candidate boundary, not
permission to omit any shard, receipt, frame, or selector check.

| Artifact | SHA-256 |
| --- | --- |
| Optimized CLI | `c7712564918ed8c36d04362a096cb5d1ea827ccbf92e70197cf727a41db8829d` |
| Source manifest | `b7fbef10eff06477707d28206500fa192b3d4d2690da4a673c3af3b4ba3e4ec4` |
| Build log | `2be325cc20a7790f3b462faac2a6e197297e86e18d012f25640c7c721c136aaa` |
| Optimized run log | `6448027b4f13f3b9fe9a109e17aa38e24feaa8b2daa4e1f4b5b7f48c0362a344` |
| Low-memory phase run log | `03577740053c4ee87cb18dc983acb6075ef4872840af068dba844575a21435a5` |
