# Writable EC file chunks: fetch receipts with the data shards

After verifying a hosted manifest, a writable mount still read each
chunk's receipts synchronously under the Pool owner. The candidate
posts the three pinned receipt copies together with the two data shards.
During a hosted append, every fetched frame must end at or before that
member's append start. Completion checks the live inode, roster and raw
slots before interpreting returned bytes. The exact manifest generation
and length, receipt agreement, target digests and logical payload digest
must all verify. The chunk path does not fetch parity payloads or repair
media. Unsupported shapes still use the existing authority. The
[Rocq model](../../../proofs/local-root/WritableHostedManifest.v) checks
exact generation and current-slot preconditions.

## Disposable Linux FUSE

The baseline stalled an unrelated same-mount read when the owner held the
exact tail-chunk receipt. A separate Pool kept reading. With the candidate,
held data-member and parity-member receipts both allowed the same-mount
and peer-Pool reads to finish before release. Damaging a current parity
receipt returned `EIO` without delivering bytes. If a mounted rewrite or
truncate superseded that receipt before release, the read returned the
exact replacement range or EOF instead. Cold reopens were byte-exact.
The unrelated append and append-failure checks passed, as did FIFO,
queued interruption and owner loss. An earlier prototype retained the
owner guard across reacquisition and timed out; the tested runtime
explicitly drops that guard before validating chunk bytes.

## Ordinary mounted comparison

Three alternating runs per role with four clients and a clean writable
reopen verified both 2 MiB passes. Median throughput in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.278 | 10.938 | 35.650 |
| Candidate | 0.371 | 23.345 | 87.981 |
| OpenZFS RAIDZ1 | 5.517 | 34.156 | 272.990 |

Write CPU steal was 32.2–39.1%. The medians moved in the expected
read direction, but the spread and unqualified writable pipeline do not
establish a throughput gain or OpenZFS parity. The runtime remains
private. Attached and degraded Pools, transformed records, and general
allocator/publication progress remain outside this result.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `4b4ff6a388d120741c4c648c1e40e2a976a3a7d3` |
| Runtime | `c8f33d2623fa497496ae57ccbec931284120504e` |
| FUSE fixture | `4e8bd2945970f482f7b27ef4dca0f31fd428dd54` |
| Candidate CLI | `6464e10d6bae1758428f3718598d631b2f78352a552490909941b945616c96d0` |
| Baseline hold | `2a09b3cd3e75a75fc6775cf6230d1c4b934061d88bfbf55e4d4d94766341be90` |
| Data receipt hold | `31ce8761aaf387c16f8cda9e15806cf226e6944d21b0dc245c790723c7dcf560` |
| Parity receipt hold | `393385721b90af8928df8e495911a8c1201fadaef4a46618c687ca4a8ece138c` |
| Current receipt damage | `a683891c555e136ff08e240c5dabcc0b27944a38e38c7b1f06c67a940ba4a6a2` |
| Mounted comparison | `ea4726055a78db853daa2e657eb0b4e199789160b14fdc928fc392bc3ec156ef` |
