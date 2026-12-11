# Two disjoint writes on the current FUSE singleton

The private candidate reserved two one-use slots on the same raw
member. Two ordinary buffered 64 KiB writes to different empty files
used the actual FUSE receive loop and the shared write provider, with
no per-mount I/O worker. Only the Pool could publish filesystem state.
The two immutable keys were distinct by inode; the completion checked
the target inode and exact chunk key rather than rejecting a write
just because the other inode had committed. The fixture used a fresh
128 MiB disposable image per case and disabled kernel writeback cache.

| Test | Result |
| --- | --- |
| Two write workers, A stopped at the provider's `fdatasync` | B wrote and read back a disjoint member frame, then `write` and `fsync` returned before A was released. A was still pending and its file was empty. After release both files reopened byte-for-byte. |
| Kill the mounted owner after B's `fsync`, while A was still held | Read-only takeover refused without changing the image while the provider held the import record. After the provider was stopped, a cold read-only mount returned exact B bytes, empty A, and the unchanged guard file. |
| Flip one byte in B's exact provider frame on the cut image | Cold read-only mount refused without changing the image. This rules out recovery through a second ordinary append copy. |
| One write worker, A held at the same point | B's write reached FUSE but did not reach the member until release. A separate open and read returned exact guard bytes while A was held, as in the two-worker cases. This read used the native mount path, not the shared read provider. |

The frame offsets were 133,685,248 and 133,816,320, with 65,804 bytes
per frame. The fault changed byte 133,816,671, inside B's frame.
This was a process cut, not a power cut or either half of a selector
update. The hold was before A entered the real barrier; this tests
other requests' progress, not the kernel's behavior when the device
itself is stalled.

The candidate is not ready to ship. A same-inode rename returned `EIO`
while the provider held a body; the same empty-file rename succeeded and
survived reopen without a provider job. An earlier build also returned
`EIO` for concurrent `chmod`. The cause is not established by this
trial. The reserve still supports only two one-use slots; no cross-Pool
mounted capacity, signed-range reuse, shared mounted reads, or matched
OpenZFS performance is claimed.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `87317c636` |
| Private runtime | `1d5f02ab7e064d9c21afa1d45a5160b0b9994f99` |
| Private fixture | `64d1dbdc353f0291c0a3a0cc1f50f582ff1be293` |
| Rocq disjoint-body model | `47c445d60` |
| Linux `tidefsctl` | `155ec43cc8a40a538fdb6f73def7466a1e7eda679ae54066a4b54cd054aea308` |
| Linux provider | `1a7fce8578966769e7e2415a28d4ff2cc96f6f6930e3bbf691fe5da3f48a06ab` |
| Retained log manifest | `b3242b00f68a47fd40524ac55040b2e527bcf8d90c2b3e781ec9ee50093a540a` |
