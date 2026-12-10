# Hosted file reads: move the completion receipt reread off FUSE dispatch

The owner still selects and verifies the current receipt before posting the
read. The private candidate adds the pinned receipt copy to the same host
read request as each payload record. The two records both count against the
existing 2 MiB raw budget, with at most eight pairs per member request. The
completion path checks both record frames and compares the decoded copy
with the selected receipt before returning data. It no longer reads the
member synchronously to recheck that copy. The
[Rocq model](../../../proofs/local-root/HostedReadReceipt.v) checks the
paired indexing and the requirement for a matching copy.

## Linux FUSE progress and faults

The fixture found the selected copy on a freshly created 2+1 file member.
It armed the hold only after the provider read the matching data shard,
so the initial receipt selection could not satisfy the hold. On the
baseline, holding the completion reread delayed an unrelated read on the
same mount. A read in a separate Pool still finished. On the candidate,
the provider performed the reread and both unrelated reads finished
before release. Both Pools reopened byte-exact.

Damaging the provider's receipt record returned `EIO` without delivering
data. A clean retry and both reopens were exact. The singleton EOF tail,
EC FIFO saturation, queued interruption, and owner loss while the
provider still held a physical read also passed.

## Ordinary mounted comparison

Three alternating runs per role on the [four-client workload](RESULT.md)
verified both 2 MiB read passes. Throughput medians in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.297 | 4.720 | 3.948 |
| Candidate | 0.311 | 2.908 | 26.940 |
| OpenZFS RAIDZ1 | 4.585 | 119.792 | 163.338 |

Write CPU steal was 33.8–40.7%. Candidate warm reads ranged from 1.020 to
98.213 MiB/s. The mixed results do not qualify a throughput improvement
or isolate a regression. The runtime remains private. Manifest and initial
receipt selection can still block admission; the tests do not qualify
transformed, degraded, or writeback-cache mounts.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `d1da5a42a379161f315a6c6c9e78ee57c8d97606` |
| Runtime | `b7ca1d3525fd59f8a387adf98042a5d31f66d53c` |
| Fixture | `71d90a217a96b1be0a5bd2e1662227673ca9880c` |
| Candidate CLI | `b3586152b414288d8e2d26eef0fadccdec58294a97e59248bfa77b463911b66a` |
| Baseline hold | `5bbd75066b23a0a52b01942341b0cfa05a9ca8e73bd70c30b88eaaf781ab6b2c` |
| Candidate hold | `1b36b8ae6d60668b01a0a0f42abbb9edb04761df0a196d2a69dc706707a482ab` |
| Receipt damage | `24662b2c0668c05c65d88ac5a58f967feaf7765845455c9a8aa7141f68227044` |
| Ordinary comparison | `0a6000854ab15354274d77549169790040104d4d697c61e6b216715fda02a85e` |

The [initial receipt follow-up](READ-INITIAL-RECEIPTS.md) tests moving
selection reads onto the provider for healthy read-only 2+1 pools.
