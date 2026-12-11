# Held append reads and same-inode overwrite

A disposable Linux FUSE singleton started with one ordinary 64 KiB
append file. The reader and writer opened the same inode before either
operation. The reader issued a buffered 4,096-byte `pread` at offset 11;
the host provider stopped before reading its selected old frame. The
writer then replaced all 64 KiB and called `fsync`.

With the strict coherency profile, the overwrite reached FUSE, completed,
and synced while the old provider read remained held. The exact old
physical frame was still intact. Once released, completion validated the
inode incarnation, data version, size and current placement receipt and
returned `EAGAIN` rather than the old bytes. A new buffered read returned
the replacement bytes. Read-only cold reopen returned the replacement
and an unrelated guard exactly.

A mutation build removed only the completion authority recheck. The same
held strict-profile request then returned the old bytes after the
replacement had synced. The fixture failed at that exact observation.
This establishes that the recheck, rather than incidental scheduling,
prevents the stale reply.

The buffered coherency profile did not exercise that overlap: the writer
entered `pwrite` in the application but did not reach FUSE until the
held read was released. It then completed and synced, and fresh/cold
reads returned the new bytes. This is kernel serialization, not evidence
that buffered completion could safely omit the authority check.

This private route still returns `EAGAIN` to the application instead of
retrying internally. It covers one plain singleton chunk. It does not
qualify multi-chunk reads, truncation or rename races, compressed or EC
data, writeback-cache completion, bounded retries, or product activation.
No runtime or cache policy changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Checked private fixture | `667b9dcb187f1e6fd87ee815f3310922e6b6246b` |
| Checked private runtime | `7427a85d31caecaa13acebefb81907f017f00a59` |
| Negative-control source | `26caf772ad5e2363f646632f668a89508d215287` |
| Negative-control `tidefsctl` | `f86a71f73a88ddd86ff8b093a6cf040239c114404fb62a7dc5421d8c9f09cbfb` |
| Checked Linux `tidefsctl` | `d0f1d8bf9f0f8aaeaf2186a9748d20c1829f709f32d1c9929fc0c80752e4d2b0` |
| Linux provider | `dc984f289ede7eb21531a7fe681594b6db6ffefe3b5df72507af31568441d228` |
| Retained log manifest | `a771575eb6c2ca882f207028847b21b4d8b7eaddf83fc44d683689e766b7feee` |
