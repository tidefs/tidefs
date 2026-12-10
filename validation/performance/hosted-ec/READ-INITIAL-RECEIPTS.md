# Hosted file reads: initial receipts on read-only 2+1 pools

The preceding candidate still read three placement receipts under the Pool
owner before posting a file-chunk read. This candidate uses the pinned raw
indexes to post the current receipt records on all three members and the
two data records through the same bounded host read lane. It does not
fetch parity payloads or perform recovery or repair. The existing 2 MiB raw
budget includes every fetched record.

The index only selects what to fetch. Before replying, the filesystem still
requires three matching strict receipts bound to the manifest key,
generation and length. It matches each data shard to its receipt target,
checks its digest, and checks the assembled chunk. Unsupported geometry
returns to the existing path; corruption detected after posting returns
an error. A [Rocq model](../../../proofs/local-root/HostedInitialReceipt.v)
checks the matching-copy precondition. The new path is limited to healthy,
direct read-only 2+1 imports. Writable mounts retain the previous selection
path; manifest lookup still does I/O before submission.

## Linux FUSE progress and faults

On disposable fresh file members, the baseline held an exact receipt read
before posting the payload. A peer Pool finished, but an independent read
on the same mount waited. On the candidate, holding either the data
member's receipt or the parity member's receipt in the provider let both
independent reads finish through that provider before release. Damaging
the parity member's receipt returned `EIO` without delivering bytes. Clean
retry and both Pool reopens were byte-exact. FIFO saturation, interruption,
owner loss, and the writable EC overlap regression also passed.

## Ordinary mounted comparison

Three alternating runs per role on the [four-client workload](RESULT.md)
verified both 2 MiB read passes. Throughput medians in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.310 | 7.175 | 32.154 |
| Candidate | 0.275 | 10.815 | 23.556 |
| OpenZFS RAIDZ1 | 6.529 | 187.691 | 270.021 |

Write CPU steal was 34.8–39.1%. Candidate first reads ranged from 10.081
to 21.000 MiB/s and warm reads from 21.114 to 89.182 MiB/s. The mixed
results do not qualify a throughput improvement or isolate a regression.
The runtime remains private.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `b7ca1d3525fd59f8a387adf98042a5d31f66d53c` |
| Runtime | `8e1cef4daa738b553ae09455dd6b7baed4f89ea4` |
| Fixture | `70d7625aba3723d0d3ad44630479318d36b58ebb` |
| Candidate CLI | `a5c3465389e16aabc18dd692844e392189d990c0a2625a035538c3e6f1a100f5` |
| Baseline data receipt hold | `38f5ac5274bf71611f2e05f4036cbc478fcd177c49c2d03fbed56635178b65cc` |
| Candidate data receipt hold | `eebe8a1dff236364e9c720d51f3cf1f69102b0ef6303309be162c6823c0d5443` |
| Candidate parity receipt hold | `084b900ce09f64bd0460842f5fa52d4408a7f8212937073f6020977e7f90aa4f` |
| Damaged parity receipt | `7475d22656eb919a66bb7d46efca6efbb728f286503bb644ca491e69aac1340d` |
| Ordinary comparison | `782fa302f3331b706289421a59cbd001854b9b3eed38bebdcb2d50a502e42f1a` |

The [manifest follow-up](READ-MANIFEST.md) moves bounded content-layout
reads onto the provider before selecting the file chunks.
