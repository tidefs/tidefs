# Shared provider reads of selected detached FUSE data

Two ordinary Linux FUSE mounts in separate Pool owner processes read a
selected detached chunk through one host provider. Each Pool had a
fresh 128 MiB disposable singleton. A buffered `pread` read 4,096 bytes
from file offset 11. The provider received the exact import record,
the member descriptor, and a fresh result buffer. It read the entire
65,804-byte frame at member offset 133,685,248. The mount checked raw
framing, the receipt, the content checksum and the current inode before
replying. Neither mount started an I/O worker of its own.

| Test | Result |
| --- | --- |
| Two read workers, A held before its member `pread64` | B returned exact bytes through the other provider worker; A remained pending. |
| One read worker, same hold | B posted to the provider, but its member read did not start until release. A separate ordinary guard read on A's mount completed during the hold through the native path. Both mounted reads returned exact bytes after release. |
| Kill the mounted owner while A's read was held | Takeover refused without changing the image. Once the read returned, takeover succeeded without a provider restart. Both selected files reopened exactly. |
| Change byte 133,685,599 after A posted but before the provider read the member | FUSE returned `EIO` without changing the damaged image. B's hosted read returned exact bytes. After the fixture restored the byte, both files reopened exactly. |

This is a private Linux route for one already-selected plain detached
chunk on a `noatime` mount. Pool metadata lookup and completion
revalidation still use the owner. The tested ranges are not reused,
and each post has a fresh result buffer; this is not a reusable
multi-member slot allocator. The [mixed-load follow-up](MOUNTED-OPPOSITE-LANES.md)
checks mounted write-versus-read saturation. Ordinary append records,
stale-data races with overwrite, and matched OpenZFS throughput still
need separate tests. No product runtime changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `465cc06518239f10b7ca772039d10c5c0aa33ca6` |
| Private fixture | `8d4482ae31cd8ea1d9ccf2169199ead1763650d5` |
| Rocq terminal reply model | `75c2960f4` |
| Linux `tidefsctl` | `23b0f129196037a05bc3012ec4b0a76fff62e590242ee03d21e3575b68e22fbe` |
| Linux provider | `3577a896ae78d941f2ccd50b764ad50d2468fa3aec7b7a760eeccaede694dc8c` |
| Retained log manifest | `2afe9957d6531b77c0329e94ecf16d1b684c6074e5f92eb4f27f24628e147da1` |

The [append-frame follow-up](MOUNTED-APPEND-PROVIDER-READ.md) covers
data written by ordinary singleton append without the detached slots.
