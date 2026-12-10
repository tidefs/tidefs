# Writable EC layout reads racing a rewrite or truncate

A healthy writable 2+1 mount can fetch a committed manifest through the
host read lane. The original implementation checked the current raw
locations before verifying the returned frames, but checked the inode
only after verification. A buffered rewrite or truncate could supersede
the layout without moving its raw records. Clean superseded reads retried;
a damaged superseded completion could still return `EIO`.

The candidate checks live inode eligibility and identity first, under the
same owner guard used to check indexed locations and choose chunks. An
obsolete completion retries through the ordinary read path without
interpreting its bytes or errors. Damage to the current layout still
returns `EIO`. The [Rocq model](../../../proofs/local-root/WritableHostedManifest.v)
checks the distinction between those outcomes.

## Disposable Linux FUSE

The provider held an exact layout shard for a direct tail read. A mounted
same-file rewrite or truncate completed before the hold was released.
The baseline returned the right bytes or EOF if the old shard was intact,
but gave `EIO` for both mutations if that old shard was damaged. With the
candidate, intact and damaged old completions both returned the exact
replacement range or EOF, without a chunk fetch from the old layout.
Unrelated same-mount and peer-Pool reads finished before release.
Both Pools reopened exactly after syncing the change. Current layout
corruption, writable parity corruption, incomplete append, and FIFO
pressure checks also passed.

## Ordinary mounted comparison

Three alternating runs per role with four clients and a clean writable
reopen verified both 2 MiB passes. Median throughput in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.269 | 7.436 | 10.448 |
| Candidate | 0.329 | 18.187 | 23.979 |
| OpenZFS RAIDZ1 | 5.816 | 18.950 | 11.937 |

Write CPU steal was 33.6–39.7%; candidate first reads ranged from 2.606
to 30.147 MiB/s and warm reads from 4.880 to 42.329 MiB/s. The timings
do not establish a throughput gain or OpenZFS parity. The runtime remains
private. This work does not move writable file-chunk receipt selection or
cover attached or degraded Pools.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `10c868d80692258b5f0b34e8dd2657e5394c3095` |
| Runtime | `4b4ff6a388d120741c4c648c1e40e2a976a3a7d3` |
| FUSE fixture | `9aa5acc2318c337a48d87b933aaf5c5500c1f7c3` |
| Candidate CLI | `832d718068b6fa04c947a0383754a7d80ca43c39b664a1108971bdd03fcfcf8b` |
| Baseline damaged rewrite | `014ca75f667b74bc247924a6907320c2c89ce1a41077ec83a36a18601f1b5ea4` |
| Baseline damaged truncate | `fff7cb5e9f7173ba45369f76fd74ab60c88f0b6ed1354738383d300e00844a63` |
| Candidate damaged rewrite | `6a3ceafaef0f57cac8f0519aa5c9e5a6f8b8b77b3adcb154440913101f057ec0` |
| Candidate damaged truncate | `f7f9f5e740d4d308c4119d1b8bf065daa6e4c2b0584607ea2cdfed8069d9571d` |
| Current writable parity damage | `4859b289a814437a783e5e14687d228ac81b3cf7aa5e7707c56fc8c809f9fc8d` |
| Mounted comparison | `ff8a5112a5c68295e2bbd97ef01d9be330b0d1f0565ef94740477e1f68f8feb9` |

The [writable chunk follow-up](READ-WRITABLE-CHUNKS.md) checks current
receipt reads after the manifest has cleared the live inode check.
