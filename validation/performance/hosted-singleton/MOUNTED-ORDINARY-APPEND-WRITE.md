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
same-Pool write scaling, prepared-batch reuse, or matched OpenZFS
throughput. The follow-up below covers specific failure and publication cuts. No product runtime or
format changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `52b421b6a3d95e02a67c9644fea004ac16b733a2` |
| Private fixture | `2d2ef1ad93706b2fb3ff9bfa6d8650e9551b3db5` |
| Linux `tidefsctl` | `71534f2cca1d13d81977ad836637eaf80394bf434830d1e804640ad745a330e7` |
| Linux provider | `2c9473fb88f4befd9f1ded3b37d4bf3b9fd857580d9fb5eb171d4fb0fd352799` |
| Retained log manifest | `9f0b7699348e9f8fe78c889a8093a1c878545b5440e1285238e38641f7e46746` |

## Readback and publication cuts

Four disposable Linux FUSE members ran the same private binaries. A provider
probe captured both canonical receipt selector copies immediately before the
ordinary 66,393-byte prefix write. Every case used a fresh image. Each read-only
reopen left the stopped image unchanged and returned the exact guard and warm
file alongside the expected target file.

| Cut | Observed selection and recovery |
| --- | --- |
| After `fdatasync` and successful exact readback, before the provider returned its result | The mounted file was still empty and no WRITE replied. Both selector copies stayed at receipt birth 112. Killing the owner and reopening while the provider was still alive and held at the result send recovered the empty file. By then the provider had released member custody. |
| After the buffered WRITE reply, before fsync or close | The live file had the full length. Killing the owner left both selectors at 112 and recovered the empty file. The WRITE reply was not a durability acknowledgment. |
| Provider readback mismatch | A single byte of the provider's observed data was flipped after the actual member read, without changing media. The WRITE and a later competing WRITE returned `EIO`. The test mount withheld label export on teardown; the image and both selectors at 112 were unchanged. Cold reopen recovered the empty file. |
| Successful WRITE and fsync | The selectors advanced from 112 to 140 by the live observation. Cold reopen recovered all 65,536 bytes, exactly. |

These are process cuts and a forced readback mismatch, not simulated power
loss or media corruption. They do not cover every root selector write or a
native writable recovery after the mismatch. No runtime was promoted.

| Item | Revision or SHA-256 |
| --- | --- |
| Private cut fixture | `e38c82ba002871e79430e1cbef5cad1a90a98633` |
| Retained cut log manifest | `abea1bda5e2a26a9543a638c858b835631100fc27afac7414faaae66609b6e28` |
