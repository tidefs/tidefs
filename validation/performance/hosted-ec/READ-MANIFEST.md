# Hosted file reads: verify the manifest before posting chunks

The preceding candidate still read a file's content layout synchronously
before contacting the host read lane. This candidate uses the existing
read-only 2+1 path to fetch a bounded versioned layout, up to 1 MiB
assembled. It verifies all three receipt copies, the two data shards and
the assembled layout. Only then does the owner match the inode generation,
data version and size, check the layout against that inode, and post the
chunk read. Both stages use the same pending FUSE request and admission
slot; neither installs a per-mount executor. The [Rocq model](../../../proofs/local-root/HostedManifestRead.v)
checks the verification, current-inode and cancellation gates.

## Linux FUSE progress and faults

The fixture held the exact content-manifest shard for a 1 KiB file tail on
fresh 2+1 file devices. On the baseline a separate Pool kept reading but
an unrelated read on the same mount waited. On the candidate both reads
finished before release. The provider did not read the file chunk until
after the manifest was released; the reply and both cold reopens were exact.

Corrupting the manifest record returned `EIO` without posting a chunk read.
Interrupting the held manifest returned `EINTR` before release and did not
post a chunk after the manifest read drained. Both cases passed clean retry
and exact cold reopen. FIFO pressure, queued interruption, owner loss with
physical reads still held, and the writable EC overlap regression passed.

## Ordinary mounted comparison

Three alternating runs per role on the [four-client workload](RESULT.md)
verified both 2 MiB read passes. Throughput medians in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.244 | 25.605 | 10.302 |
| Candidate | 0.265 | 26.832 | 115.929 |
| OpenZFS RAIDZ1 | 2.223 | 9.292 | 230.962 |

Write CPU steal was 33.3–49.8%. Candidate warm reads ranged from 8.220 to
129.550 MiB/s; OpenZFS first reads ranged from 3.551 to 253.811 MiB/s.
The spread does not qualify a throughput improvement, regression, or
OpenZFS parity. The runtime remains private. The change covers bounded
layouts on healthy, clean read-only 2+1 imports. It does not qualify
inline, oversized or transformed layouts, writable or degraded imports,
or attached datasets. Inode and namespace admission still use the owner.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `8e1cef4daa738b553ae09455dd6b7baed4f89ea4` |
| Runtime | `4b06a2c4b2959cbb8554b255b6dcebd1b1b201e4` |
| Hold and damage fixture | `b36ec49dabe00fb4c05cc35fe280867f8e7c1c1f` |
| Cancellation fixture | `40736e57823f818857b3855abba27c5d02c2d645` |
| Candidate CLI | `53b464729e7ccbf5a3d7d65cebdb2179c532826a9aaebb53ce2177a2738740d5` |
| Baseline hold | `b9661f2d1f22f96db90e92401bbcdbf9fee9c0a37734b616951418c0b8571712` |
| Candidate hold | `2d19c7e1f06d190b0279b07879bc0363df110679c7ecc9085ec9fa123510946d` |
| Manifest damage | `db65605c1f33b264c51410bb2cbffb58ca33961c5787afb609c5dc228a97451a` |
| Manifest cancellation | `be9bf11da623b80df139841830ccce67cc947116b409ab6eafe595facd410915` |
| Ordinary comparison | `9dcf642d2571758eb2e50f043f2f19339cea4920ece37a0416557ece20dfa576` |

The [layout-only follow-up](READ-LAYOUT-ONLY.md) checks reads that need
no chunk after the manifest has been verified.

The [writable follow-up](READ-WRITABLE-MANIFEST.md) checks layout reads
before an unrelated append completes.
