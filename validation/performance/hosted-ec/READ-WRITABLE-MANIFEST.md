# Hosted file reads: committed layouts on writable EC mounts

On a healthy writable 2+1 Pool, the candidate admits a bounded layout
from the live index. If a hosted append is outstanding, every record must
end at or before that member's append start. The provider fetches all
three layout shards and three receipt copies. Completions check the frame,
receipt, target digest and logical layout; unlike file chunks, the
writable layout also verifies the parity shard. The owner compares the
live roster and each indexed location before accepting the layout. The
filesystem then checks the live inode generation, data version and size
before posting chunks. This does not move writable chunk receipt selection
or grant the provider mutation authority. The
[Rocq model](../../../proofs/local-root/WritableHostedManifest.v) checks
range exclusion, the completion gate, and parity refusal.

## Disposable Linux FUSE

The fixture first held one member's write for an unrelated file. While
this write was still held, it stalled the exact layout shard read for a
committed file. On the baseline the Pool owner read that shard, and
another read on that mount waited. On the candidate the provider read
it, and an unrelated same-mount read and a separate Pool both finished
before either release. After the layout release, the committed file read
finished before the append release. When the held shard was the layout's
parity record, transient corruption returned `EIO` without posting any
file chunks. The two Pools reopened with exact contents. An incomplete
append returned `EIO` and reopened without acknowledging the failed
write. Read-only tail and FIFO checks and singleton writable rewrite and
truncate regressions also passed.

## Ordinary mounted comparison

Three alternating runs per role with four clients, fresh Pools and clean
writable reopen verified both 2 MiB passes. Median throughput in MiB/s:

| Role | Write + fsync | First read | Warm read |
| --- | ---: | ---: | ---: |
| Baseline | 0.298 | 9.748 | 13.694 |
| Candidate | 0.297 | 4.388 | 30.047 |
| OpenZFS RAIDZ1 | 4.777 | 7.141 | 42.579 |

Write CPU steal was 33.9–40.3%, and candidate first reads ranged from
3.253 to 42.975 MiB/s. The lower first-read median and higher warm-read
median do not qualify a throughput improvement, regression estimate, or
OpenZFS parity. The runtime remains private. The mounted fault test covers
an unrelated append; it does not qualify every same-object rewrite race,
a degraded import, or attached datasets.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Baseline | `86a56df8e7b3f3b45bb091f0f7ac89d9376a74d7` |
| Runtime | `10c868d80692258b5f0b34e8dd2657e5394c3095` |
| FUSE fixture | `d59ff9bc4` |
| Comparison runner | `ecf013e5773a86dbbc706a1c4b5921a344a2f179` |
| Candidate CLI | `6143306ba1f6b899bc0c084c715d28ca359ab3e414c7949e222b97a8060b7713` |
| Baseline hold | `8705f69f7a959aaf8166aadf02224260b32ad68838fd2f53cf92973303efff94` |
| Candidate hold | `d719f83d624615304a2eaf831c77fee56cc1f47c8d1076b26b8a893a608bbb0b` |
| Layout parity damage | `4859b289a814437a783e5e14687d228ac81b3cf7aa5e7707c56fc8c809f9fc8d` |
| Incomplete append | `dd311b74b1861e4a8362421f1d07d14101d43f495fb00d72781368bd333198e8` |
| Mounted comparison | `75bbb672337526bdbc4dd69787ac624b79a9b129e39e364e2a4505c695b37f5f` |

The [same-file race follow-up](READ-WRITABLE-RACE.md) covers a rewrite
and truncate superseding the in-flight layout.
