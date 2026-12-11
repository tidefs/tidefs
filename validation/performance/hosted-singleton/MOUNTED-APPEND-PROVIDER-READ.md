# Shared provider reads of ordinary singleton append records

The private candidate extended the mounted provider read to plain raw
records written by the ordinary singleton append path. The writes used
no provider or detached marker. Each Pool was mounted again for a
buffered `pread` of 4,096 bytes at file offset 11. The provider trace
observed the complete 65,804-byte frame at member offset 317,507 on each
of the two disposable 128 MiB images.

The caller checks the selected receipt and reads only the raw header
locally to qualify the payload. It pins the existing raw generation
before transferring the member descriptor, the exact import record,
and a fresh result buffer. A separate socket reports when the queued
or executing request no longer owns those descriptors. The generation
pin cannot be released just because the reply is canceled. The mount
checks the returned frame and revalidates the receipt and live inode
before replying.

| Linux test | Result |
| --- | --- |
| Two read workers; A held before its member `pread64` | B returned exact bytes through the other worker. After A's owner was killed, takeover refused without changing the image until the provider finished A. Both files reopened exactly with the same provider still running. |
| One read worker, same hold | B posted but did not reach its member until release. A separate same-mount `stat` completed during the hold. Both reads and the cold reopen were exact. |
| Flip byte 317,858 after A posted but before the provider's member read | The application received `EIO`; the damaged image did not change. B read exact bytes through the provider. Restoring the byte let both files reopen exactly. |
| Detach the busy FUSE mount and signal its owner to shut down | The owner did not exit while the read was held. After release it exported and exited successfully; both files reopened exactly. Normal export was not used for this arm because its non-lazy unmount refused the busy mount. |

This path still selects and revalidates metadata under the Pool owner.
It covers one plain chunk per read on a named development singleton;
it does not qualify compressed or EC data, reusable group buffers,
or general append-write routing. A separate [mounted write trial](MOUNTED-ORDINARY-APPEND-WRITE.md)
checks one ordinary append prefix. The [hung-provider follow-up](MOUNTED-PROVIDER-READ-SHUTDOWN.md)
checks bounded owner exit after the FUSE connection is aborted. The [checkpoint-pressure follow-up](MOUNTED-APPEND-PIN-CHECKPOINT.md)
checks allocator pressure during a pinned read. The [same-inode overwrite follow-up](MOUNTED-APPEND-STALE-READ.md)
checks completion revalidation. These tests do not force allocator
exhaustion or measure matched OpenZFS throughput. No product runtime changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `7427a85d31caecaa13acebefb81907f017f00a59` |
| Private fixture | `a94651c0daa84b673184f504c738454492e6ca60` |
| Rocq pin model | `8e1f3cb95` |
| Linux `tidefsctl` | `d0f1d8bf9f0f8aaeaf2186a9748d20c1829f709f32d1c9929fc0c80752e4d2b0` |
| Linux provider | `dc984f289ede7eb21531a7fe681594b6db6ffefe3b5df72507af31568441d228` |
| Retained log manifest | `2fc642b293ad7072b58b7932345ff556a9642a9b6cff916e5baef5177eefe797` |
