# Mounted progress at the canonical receipt selector

On the private singleton carrier, the same-mount progress test fails when
an ordinary `fsync` holds the canonical selector. Linux queued a second
file's ordinary buffered `pwrite` in `fuse_simple_request`, but the owner
did not read its WRITE from `/dev/fuse`. It did not reach the member or
reply. A separate Pool wrote a fresh file and completed `fsync` through
the same host provider during the hold. The provider was not saturated.

## What the hold proves

The interposer paused the mounted owner immediately before a real 80-byte
`pwrite64` at one of the two raw canonical receipt selector offsets. It
verified the preceding FUSE WRITE and FSYNC and compared both selector
copies against their exact prior bytes. At the second copy the first copy
had already passed its own `fdatasync` and readback: it was one generation
newer, and the second still held the predecessor. No reply was visible
for the held sync at either boundary.

| Hold and action | Exact outcome |
| --- | --- |
| Before the first copy; release | The second file's WRITE then reached `/dev/fuse` and the member. Both file syncs completed, and both files and the guard reopened exactly. |
| Before the first copy; kill the owner | Both copies still named the predecessor. Both files reopened empty, the guard exact. |
| Before the second copy; kill the owner | One copy named the successor. The first file reopened exact despite the missing sync reply; the second was empty and the guard exact. |
| Control: hold the provider before the first file's body write instead | The second file reached a disjoint range, completed `fsync`, and reopened exactly. |

Both Pools were disposable file-backed singletons on Linux
`6.8.0-147-generic`. Each cut reopened the peer's acknowledged bytes and
guard exactly. This is process-loss evidence, not power-loss evidence or
an invitation to remove the second selector copy. Recovery and the
success reply have different requirements. No runtime changed, and no
new throughput or latency claim is made. The
[matched singleton comparison](BUFFERED-SELECTION.md#matched-openzfs-bracket)
still fails the performance gate.

## Selector execution and acceptance

The active raw selector now carries the exact preceding member choice
through copy I/O and checks it again before accepting the result in
memory. It still runs inline. In the [Linux FUSE regression](../../selector-activation/run.py),
owner exits before either copy retained the same recovery boundary as
above. Erasing the first copy during the second write refused both the
original `fsync` and retry; read-only reopen recovered the successor
from the remaining valid copy. No media format or barrier changed.
[ExactSelectorActivation.v](../../../proofs/local-root/ExactSelectorActivation.v)
checks the predecessor and the required final first-copy evidence.

The Linux release fixture used source `8e30d4beff2dfb8e502361f1322a025c1bc65152`
and CLI SHA-256 `e324910695a2a6cf0aa0a06dbf4f1c537d0ddf87235740791ec01e6a22b5ddc0`.
The focused Store suite passed all four selector tests. Mounted clean sync,
both cuts, and the first-copy loss case passed on disposable singleton media.
The logs are, in that order:

```text
23c91d02812fda0f4b390abb0439407917f501731a3ebef939a5afd2cf868f79
4ec1b41e0738b6172685343cc206ce54f9c4210ca3c420f2084467f6c21d6e87
19776f6f282b77bf91349f07cdc58edac03550ae1ccef6b33f1d123cf67a8b5a
73a0163952d055e9ce3caf3a687044d20ead4e608316136f0b3d76d83c076c6b
```

A [private provider experiment](HOST-SELECTOR-PAIR.md) moves the media
work but deliberately keeps the caller's join. It reproduces the same
lack of ingress and establishes provider custody across owner loss.

## Acceptance for a replacement

Reuse the actual owner cut and byte checks. While A is held at either
selector copy, require B's request to reach `/dev/fuse` and its disjoint
body to pass member write, barrier and readback. B must not publish
a second root or report sync success until its own exact dependencies
and selection are durable. A held selector must retain the exact
predecessor, prepared receipt and copy order, member descriptions and
completion credits. Keep the existing reopen fence if a post or completion
is uncertain; no retry may replace an in-flight selector. Do not remove
or combine the two copy barriers to achieve progress. The models for
[exclusive selection](../../../proofs/local-root/PoolExecutionOrder.v)
and [selector-pair acknowledgment](../../../proofs/local-root/ReceiptedCheckpoint.v)
state separate conditions; neither models mounted progress.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `19b44ef46a347f7211b86fac3808e23a5b1ceceb` |
| Fixture | `8848317fcc618ed5d1f8aff0990f11ade1adb674` |
| CLI | `9a3b286f9db1d75c92f8e0bb85be1b2e0e7a60c9d7406d959e4f5a23b4ef2c3c` |
| Provider | `07c01e50c9ab41281b2609f21c9ba2dedd647a912085545b049bfc860f0777a0` |
| Release | `1d7787d8783549c0c21ac2edbf000b2225c0f3cd103a18c4dc87b96b930c4a44` |
| Before copy 1 | `72afd7aff17b7b6a3145b5ae0f7f1f2fcb593418492e9701263224037e08ab83` |
| Before copy 2 | `b8580fb852f22bfaa85120dec65db6f9de61bee5096cefd78616ad526527d06a` |
| Body-hold control | `bb406c7ac3bcc91353b921a9c562d173a48f2758523b7d3e1dab6157bfdd868e` |
