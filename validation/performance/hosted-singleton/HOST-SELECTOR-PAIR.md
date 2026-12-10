# Canonical receipt selector pair on the host write lane

The private singleton candidate submits both copies as one job on the
existing host-wide write lane. The request carries 160 immutable bytes:
the exact predecessor and its successor. The worker derives the fixed
member offsets and copy order, checks both old copies, issues one write,
`fdatasync` and readback for each successor copy, then rechecks the first
copy after the second barrier. A failed or uncertain post does not become
a second media attempt. The worker holds the received member and import
descriptions for the job; it has no authority to choose or install the
Pool's live root. The owner accepts success against its own predecessor.
Selector repair stays local.

This test carrier still waits inside the existing FUSE callback. It is
not a change to mounted scheduling. While the worker was held, an
independent ordinary WRITE on the same mount stayed in the kernel; the
owner did not consume it from `/dev/fuse`. Another Pool did a fresh write
and sync through the other provider worker. Releasing the first Pool
allowed both same-mount files to sync and reopen exactly. The companion
body-hold control still allowed independent same-mount file sync.

| Worker cut or fault | Observed outcome |
| --- | --- |
| Before copy 1 | No sync reply. After owner death, import refused until the provider died. Cold reopen returned the predecessor. |
| Before copy 2 | No sync reply. The first copy had crossed its own barrier. Takeover still refused during provider custody; cold reopen returned the exact successor. |
| Erase copy 1 during copy 2 | The post-barrier readback refused `fsync` and retry with `EIO`. The surviving copy recovered the exact successor. |

Every row checked the peer's acknowledged bytes and guard, the original
Pool's guard, and the unselected second file. These were owner/provider
process cuts on disposable file-backed Linux singleton media, not power
cuts. The [Rocq model](../../../proofs/local-root/HostedSelectorPair.v)
checks the predicates for posting, exact completion and owner acceptance;
it does not prove socket transfer or mounted progress.

Keep the runtime private. This validates the provider step, not a
performance result or a new release. The next implementation must park
the FUSE reply and release dispatch and the owner while a verified prepare
holds one publication ticket. While the selector is held, prove that a
second same-mount file reaches the member and completes its own body
barrier and readback, without starting a second selector. Retain the
exact cut rules and the takeover refusal. The previous
[matched singleton comparison](BUFFERED-SELECTION.md#matched-openzfs-bracket)
still fails the OpenZFS gate.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Runtime source | `405dcd4b6ffeccf1b2d0b7083f1c9b3294532b90` |
| Mounted fixture | `b5ccc7738cfeeb2f73fd2ea4b950b754654b0d8f` |
| CLI | `0bd44304da3b37c13eb0f08cd5bf556b0f774ce0489b64abd5fbfc96bbda2f9b` |
| Provider | `7b5de4b7c573c9e2ec92f1195a1548bd441c542fb7b77d485011d4314705aa74` |
| Release | `a14ba4aa99fd8efd21d160ef3251c471c241d763307b98271f6237fc8c760206` |
| Before copy 1 | `5ff4fff29653f5c5c8644df4381a408c34dd73ba8d9b33b6955277c565815eb8` |
| Before copy 2 | `67f12fd84afe19f2f1bb711fd8fb30844c972f6a799904c3a82a123b794a1e9f` |
| Lost copy 1 | `8648eee77fad4a29d32f6cb9ae0d80df3ffdce146639883d09407e68e96d82c2` |
| Body-hold control | `bb406c7ac3bcc91353b921a9c562d173a48f2758523b7d3e1dab6157bfdd868e` |
