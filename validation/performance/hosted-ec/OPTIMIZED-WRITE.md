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

## Staged-shard trial

Do not ship the in-place verification trial. With the earlier optimized
binary, a separate owner trace found one buffer drain at 52.82–53.34 ms,
10 dependency-batch calls at 67.06–68.22 ms total, 30 raw frame scans at
6.73–6.76 ms, and 72 strict EC reconstructions at 19.72–20.58 ms. These
functions overlap by nesting; do not add their elapsed times.

The trial borrowed post-barrier frame slices for newly staged non-root
Data objects on a complete direct raw 2+1 roster. It retained every
shard identity and digest, optional Store read checksums, logical payload
verification, receipt copies and selector barriers. It did not touch
writable-open recovery or existing-object retry. The private Rocq model
checked that all three observations and exact receipts were needed, and
that matching systematic slices gave the same logical payload. It did
not verify the Rust implementation or the device observations.

A separate three-run trace reached the new verifier 25 times per run
and kept 47 reconstructions instead of the original 72. The new verifier
took 5.47–5.54 ms; the remaining reconstructions took 12.83–13.15 ms.
That accounts for only a small reduction in total observed verification
work, not the full original reconstruction interval. Use the untraced
runs for the performance decision:

| Series | Stock MiB/s / p95 ms | Candidate MiB/s / p95 ms | RAIDZ1 MiB/s / p95 ms |
| --- | ---: | ---: | ---: |
| 1 | 64.50 / 123.73 | 64.74 / 123.30 | 798.49 / 9.83 |
| 2 | 65.49 / 121.96 | 64.60 / 123.65 | 707.34 / 11.05 |

Each cell is the median of three runs. All 18 runs checked 8 MiB twice
after clean export and read-only reopen. No runtime or proof change was
shipped.

A separate FUSE matrix ran stock and candidate in Strict and Writeback.
With no injection, a successful file `fsync` survived owner `SIGKILL`
with the exact 128 KiB file. A single bit flipped in the post-barrier
read buffer of either a data or parity shard made the original `fsync`,
its retry, and a later create return `EIO`. All eight injected runs
reopened with the previous empty file and exact durable guard. Read-only
reopen did not change any backing file in the 12 runs. This tests a
fault in a read observation and process loss, not damaged persistent
media or power loss. An earlier run reported the expected error on
closing a FUSE handle after killing its owner; the final runner allows
that error only after the explicit cut.

| Artifact | SHA-256 |
| --- | --- |
| Optimized candidate CLI | `1e9b880496760d4d9a84ba836d07d3ee4e34c96035e590b1b35df1381c328d5c` |
| Stock stage trace log | `685a033288a055cc231b6a07c34f5f4532895908c701cf7e5b70531673463b16` |
| Candidate stage trace log | `8397271ca296086724affccf2bff75cd3dba1c154d1d8594134b76456212b7cd` |
| Matched series 1 / 2 | `2ba3d88df73cf1333d43e1956a2d8206ea00c672000624a971700eea86daa6c1` / `1d998849b6b2dcd284f01c2661f88f748f7ecde27af6f3972d3ec7531e94eec6` |
| Stock / candidate FUSE fault logs | `9a415e2a36b74ce0c3a1b1641ad4fab5a5da89684a06e85aad92e5ed6e0c0abf` / `08edb350643081ec52420be55833f93d3437938cb34ec1f95319275aea6e4509` |

## Join member readbacks

Keep the serial path. The trial left every member flush in order. On a
complete direct raw 2+1 roster, the owner used the existing worker budget
to scan two member readbacks beside its own. It joined every scan even
after error, reported the first failure in roster order, and kept all
strict payload and receipt checking, the full dependency barrier and root
selection on the owner. It did not change writes or the on-media layout.

Use the same eight-client workload, carrier and optimized build options
as above. In each series, rotate three runs per role. The second series
uses the same candidate binary with zero extra workers for the serial
control. Each of the 18 cases verified 8 MiB twice after export and
read-only reopen.

| Series | Role | Durable MiB/s (runs) | Median MiB/s | p95 ms (runs) | Median p95 ms | Median export and reopen ms |
| --- | --- | --- | ---: | --- | ---: | ---: |
| 1 | Unmodified | 66.80 / 65.37 / 66.84 | 66.80 | 119.51 / 122.09 / 119.53 | 119.53 | 122.22 |
| 1 | Parallel | 68.47 / 66.58 / 64.75 | 66.58 | 116.55 / 119.91 / 123.27 | 119.91 | 122.57 |
| 1 | RAIDZ1 | 761.03 / 767.70 / 786.40 | 767.70 | 10.27 / 10.23 / 10.00 | 10.23 | 103.38 |
| 2 | Serial | 66.73 / 62.75 / 67.37 | 66.73 | 119.60 / 127.31 / 118.44 | 119.60 | 122.66 |
| 2 | Parallel | 68.25 / 66.39 / 67.10 | 67.10 | 116.99 / 120.26 / 118.90 | 118.90 | 122.54 |
| 2 | RAIDZ1 | 650.35 / 920.21 / 797.94 | 797.94 | 12.13 / 8.47 / 9.87 | 9.87 | 99.50 |

Both comparisons moved the two mounted medians by less than 1%, short
of the trial's 10% gate. Some rows also exceeded 5% variation. Neither
runtime nor proof changed on `master`.

A separate test varied Strict and Writeback, and ran the unmodified path,
the candidate without credit, and the admitted candidate. Each ran one
healthy case and three cases that changed a byte in the post-barrier
read buffer of one member. The affected file sync, its retry and a later
create returned `EIO` in all 18 fault cases. By the time the first sync
returned, all three member reads had completed, including an independently
held peer. The fixture saw three thread IDs with credit and one without.
After owner `SIGKILL`, the healthy cases recovered the entire 128 KiB;
affected cases recovered the prior empty file. All 24 recovered the
independent guard and left all three members unchanged during read-only
reopen and export. This does not test physical power loss. A private Rocq
model checked the join, refusal order and all-success gate; it did not
verify Rust, thread scheduling or device I/O.

| VM104 artifact | SHA-256 |
| --- | --- |
| Candidate optimized CLI | `a5af42bc3329367bf6471637fc4635c9000c4206c46fc58183216d9c45e73cb6` |
| Candidate source delta from `4fba7798b4` | `8d0fb108f506e7d6af2ee3ac6848d7d93a9cf5e256632abf262a56528e8017e5` |
| Rotated series 1 / 2 | `44f3bab1f32a6305efc6351be3f34e8b8e7196b9b23834c7b2cf17c317f91aeb` / `c57cf51b4351be63d4cf4d1f3757cfa4b446794168c2803148f3e2f800abc2d8` |
| Recovery matrix | `6fe36620355e7393cca9165d94ebc6596050c396251aca1f018b6383141616a9` |

## Receipt-owned root shards

Do not ship this trial. It used the existing Pool-owned append for canonical
root shards on a complete direct raw 2+1 roster, without copying those shards
into a second Store transaction. It retained serial member barriers, strict
root and receipt verification, historical predecessor reads, and the same
selector protocol. After an immutable batch, an exact unchanged seal could
cover a quiet Store. A dirty Store retained its normal drain. No layout or
reader changed.

A traced mounted pair confirmed fewer writes. Across the three member
files, the writer process made 162 ordinary record-header writes before
and 153 after. It made 183 versus 174 `fdatasync` calls and 78 versus 69
`fsync` calls. Counts include writable import and export, exclude pool
creation and read-only reopen, and do not count physical flushes. Tracing
is not used for the performance verdict.

For untraced timing, rotate the pinned optimized control, candidate and
OpenZFS 2.4.1 RAIDZ1 as above. Each row is the median of three runs. All 18
runs verified 8 MiB twice after export and read-only reopen. The candidate
build contains the listed source delta from `4fba7798b4`, including prior
FUSE sync and remount fixes. The timing control is the pinned baseline;
the trace and recovery control already has the read-only FUSE sync fix.

| Series | Role | Durable MiB/s | p95 ms | Export and reopen ms |
| --- | --- | ---: | ---: | ---: |
| 1 | Control | 63.37 | 125.99 | 122.92 |
| 1 | Candidate | 62.62 | 127.34 | 124.05 |
| 1 | RAIDZ1 | 739.48 | 10.67 | 102.11 |
| 2 | Control | 62.22 | 128.31 | 123.60 |
| 2 | Candidate | 63.93 | 124.81 | 124.53 |
| 2 | RAIDZ1 | 742.88 | 10.60 | 106.53 |

Both series missed the 10% throughput and p95 gate. In a separate Strict
and Writeback matrix, control and candidate each ran one healthy case and
one failed post-append root shard read on each member. The injection changed
a returned byte at the observed new shard's exact frame offset, not the
media. After owner `SIGKILL`, all four successful file syncs recovered the
exact 128 KiB. All 12 faults returned `EIO` on sync, retry, and a later
create, then recovered the prior empty file. The durable guard and all
three media images were unchanged by read-only reopen and export. These
checks do not cover a physical cut or all dirty Store work. The private
Rocq model checks when a seal can replace a drain, the all-member selection
and acknowledgement gates, and independence from the memory-only log under
the raw reopen assumption; it does not verify Rust or device I/O.

| VM104 artifact | SHA-256 |
| --- | --- |
| Candidate optimized CLI | `a0071807cde00093c909655699f59a0a13a5b4acc3bee0cae54798b6b45cafa4` |
| Candidate source delta | `a9567fe0c3f6f73d093769bf2e1350dbc32f5843bae537d51adb4cd87251acf8` |
| Rotated series 1 / 2 | `250d40ecf807d37475278d5960e50ca5005d295feb6c9d4754245a5ed5a82329` / `9a199268efdecfad647a62ee9153bac6e164acff8474879044f27afdbca60ac1` |
| Recovery matrix | `eb55cf704b4777df59443bf36a5d78f3b63c82c38f84b987e93252bf7b1c2741` |
| Writable owner trace, control / candidate | `1f52942546d14bdf0b347576da328d76849974af1b1f385fdcc11056fd9b3291` / `9d0f2a5663ea10b8852b0e56dae9db6e8caac40b71eebd886cfae70b0acce362` |
