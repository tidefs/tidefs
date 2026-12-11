# Mounted append read pins under checkpoint pressure

On each of two fresh 64 MiB file-backed singleton members, the Linux FUSE
owner wrote and synced an ordinary 64 KiB file. After remount, an ordinary
`pread` reached the shared provider for the full frame at byte 317,507.
In the control it returned before the pressure workload. In the held
case the provider stopped before its physical read. The same mounted
workload then wrote, synced and unlinked a 40 MiB file and synced its
parent directory.

Both arms advanced the ordinary append seal to selector generation 2 at
byte 42,860,544. This descriptor had no checkpoint inventory. In the held
arm both selector copies and the full 65,804-byte frame then remained
unchanged throughout observation. Releasing the read returned the exact
application bytes and let the existing idle path select generation 3
without a further app operation or remount. Both arms selected the
checkpoint at byte 66,805,760 with append interval
`[401408, 42909696)`. The inventory lengths differed across arms; the
fixture compares the selected geometry, not inventory-byte equality.

Both read-only cold reopens returned the original file and an unrelated
guard byte-for-byte, with the pressure file absent. A raw selector change
alone is not evidence of reuse: the test distinguishes an append seal
from a reclaim checkpoint by its inventory length and exact predecessor.
This trial did not exhaust the allocator, hold a hardware I/O to enforce
an unbounded stall, or change the runtime or checkpoint policy.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `7427a85d31caecaa13acebefb81907f017f00a59` |
| Private fixture | `b4cb4871a36d08ff4ba596d1e1c28d5677a9c14c` |
| Linux `tidefsctl` | `d0f1d8bf9f0f8aaeaf2186a9748d20c1829f709f32d1c9929fc0c80752e4d2b0` |
| Linux provider | `dc984f289ede7eb21531a7fe681594b6db6ffefe3b5df72507af31568441d228` |
| Retained log manifest | `8022d31b16e8b6ab9ad067cba740008e5149e03e5ab3125b4e75577972815e87` |
