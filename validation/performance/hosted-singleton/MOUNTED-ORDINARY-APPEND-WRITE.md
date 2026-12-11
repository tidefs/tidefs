# Shared provider write of an ordinary singleton append prefix

Two disposable 128 MiB Linux FUSE singletons, each in its own Pool
process, used the same host provider. A diagnostic marker qualified one
ordinary buffered 64 KiB write to an empty file. Existing durable receipt
credit and a clean raw window were required. The member used its ordinary
append frontier, not a detached slot.

The write worker installed a 66,393-byte prefix: the plain Data frame,
the ordinary receipt at the next physical birth, and a zero replay tail.
It ran `fdatasync` and exact readback. The Pool kept its live frontier and
indexes unchanged until it collected the original successful result.
Only the owner installed the records and continued with normal filesystem
publication. The worker did not select the canonical root.

| Linux test | Result |
| --- | --- |
| A held before provider `fdatasync`, two write workers | B wrote, synced, exported and reopened exact while A remained pending. Both disjoint guard reads completed. A's mounted file still had size zero. |
| A held, one write worker | B reached FUSE but its member saw no provider write until release. Both writes then synced and reopened exact. |
| A held, another write on A's Pool | The already open writer received `EAGAIN`; its file remained empty and the member digest was unchanged. |
| Kill A's owner before provider `fdatasync` | Takeover refused without altering the member while the provider held the import record. After stopping the provider, A reopened its exact empty predecessor and guard. |

An early build let idle reclaim treat a temporary append reservation as a
recovery error. The tested build leaves idle reclaim pending instead and
allows a clean file close without crossing the reserved frontier. A pending
same-Pool append still does not queue a successor. This test does not qualify
same-Pool write scaling, prepared-batch reuse, provider readback faults,
every publication cut, or matched OpenZFS throughput. No product runtime or
format changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `52b421b6a3d95e02a67c9644fea004ac16b733a2` |
| Private fixture | `2d2ef1ad93706b2fb3ff9bfa6d8650e9551b3db5` |
| Linux `tidefsctl` | `71534f2cca1d13d81977ad836637eaf80394bf434830d1e804640ad745a330e7` |
| Linux provider | `2c9473fb88f4befd9f1ded3b37d4bf3b9fd857580d9fb5eb171d4fb0fd352799` |
| Retained log manifest | `9f0b7699348e9f8fe78c889a8093a1c878545b5440e1285238e38641f7e46746` |
