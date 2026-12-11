# Reserve a detached body range with the current raw inventory

A private build carried an explicitly requested body range through the
current raw checkpoint planner, installer, and recovery. A body reachable
only through the selected Pool root survived a later serial append and
checkpoint. Without a selected reference, writing and verifying the frame
made it visible neither to raw key lookup nor to ordinary replay. No
mounted route or default capacity change was enabled.

## Use the existing authorities

The member inventory records the range, not which bodies are live inside
it. The checkpoint planner excludes it from predecessor-free staging,
the successor append window, and relocation targets. It treats the range
as immovable and carries it into subsequent inventories. Installation
still uses the current exact predecessor check and both verified raw
selector copies. Reopen checks bounds, alignment, and separation from
checkpoint metadata, append space, and retained serial records before
opening the Store. An inventory without a body range keeps its existing
encoding. The extension is experimental; it is not a product format or
an upgrade/downgrade commitment.

The canonical Pool selector still owns visibility. Reserving geometry
spends no serial birth. Installing an epoch-zero frame outside serial
replay spends no serial birth either. The fixture used the existing Pool
root dependency interface and a test mapping that names the exact body
location, birth, and payload digest. It did not open a second publisher.

## Disposable Linux checks

* On a 64 MiB file-backed singleton, the test chose an 8 KiB reservation
  in predecessor-free staging space, then used the actual checkpoint
  planner and installer to publish it. The test wrote and verified a
  detached frame; reopen still selected the exact predecessor and did not
  find the frame by key. After selecting its mapping, a fresh writable
  owner made an ordinary serial append and installed another raw checkpoint.
  The next reopen found the serial bytes and the exact detached frame
  through the selected mapping. A one-byte change in that frame made
  verification fail.
* A fault fixture bypassed only placement exclusion to install validly
  checksummed geometry overlapping the selected append window. Both raw
  open modes refused with the geometry error; the full image digest was
  unchanged after each refusal.
* Both focused tests and all 38 tests matching `raw_checkpoint` passed
  on the pinned Linux release test build. The abstract Rocq model checks
  separation and requires both geometry copies before delegation. It does
  not prove syscall ordering or cover a mounted first-copy cut.

## What the mounted port still needs

The test supplied the initial range and the body birth. It did not
reconstruct free body ranges after takeover. The [private readmission trial](CURRENT-BODY-READMISSION.md)
checks that boundary using live and retained references in test roots. Recover an exact allocation
view from the selected root and retained roots before issuing new bodies;
use durable generation credit, not the serial tail, to distinguish a new
body at a reused address. Keep range and import custody with admitted work
until terminal completion, and verify that the first-copy window cannot
admit a competing body allocator. Do not mount with an experimental split
or choose an arena size by default. Once the mounted carrier owns these
checks, rerun the [shared provider hold](HOSTED-BODY-WAIT.md), writable
recovery, and the matched performance tests.

| Item | Revision or SHA-256 |
| --- | --- |
| Current carrier base | `d17f45871` |
| Private runtime and tests | `dd3ca4a762157189e7411c2426020a18cecdfbe9` |
| Abstract lane separation and visibility model | `52d5bd2d5` |
| Three retained Linux logs (manifest) | `9e91ed509974099ec427d496616075f0c753d47c2efe0a4ad68559ce1f802b31` |
