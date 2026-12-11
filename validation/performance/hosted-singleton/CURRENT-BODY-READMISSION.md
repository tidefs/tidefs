# Readmit detached body allocation from selected references

On a disposable Linux raw singleton, a private build recovered a live
and a retained body set through the current Pool selector. It reused
only an unselected address and assigned a new birth using the existing
placement receipt generation reservation. A later writable reopen
verified the protected bodies and allocated beyond them.

## What the tests proved

The fixture used a 64 MiB file-backed Pool. The selected root named two
immutable leaves by key and digest. One represented live references and
one represented retained references. The reader required the current
placement receipt and exact digest for each leaf. It merged only
identical shared references, then checked disjoint ranges, member
identity, unique births within the durable ceiling, and the exact frame
on disk before admitting any reuse. These are fixture leaves, not a walk
of real filesystem snapshots or clones.

| Test | Result |
| --- | --- |
| Reuse after writable reopen | The new body reused the exact address of a fully written but unselected body. Its birth exceeded the preceding durable ceiling. After selecting the replacement and making an unrelated serial append, the next reopen verified the replacement, live body, and retained body. The next interval started after all three. |
| Missing or invalid census | Missing census, wrong leaf digest, conflicting duplicate birth, and damage to a retained body all refused before allocating a birth. The whole member image stayed byte-identical across each refused attempt. |
| First-copy image | The test restored one authentic predecessor selector copy while leaving the authenticated successor copy intact. Writable reopen could read the successor, but refused body reuse without spending a birth or changing the image. An ordinary Pool sync repaired the other copy; only then did the same allocation succeed. |

All three readmission tests, both earlier detached range tests, and 38
raw-checkpoint tests passed on the pinned Linux release test build. The
Rocq model checks that an admitted range cannot touch a protected byte,
that reuse requires a newer birth, and that absent census authority
cannot admit. The first-copy test recreates the media state; it is not a
power cut during a mounted `fsync`.

## Next handoff

The test path installs one body synchronously after a cold readmission.
It does not bound live queues, support a general allocation map, or
transfer range custody to a worker. For the mounted port, take the live
and retained references from the actual filesystem and Pool recovery
paths, or refuse a layout whose retained references are not supported.
The [mounted census trial](MOUNTED-BODY-CENSUS.md) identifies current
receipt-backed chunks from those roots without changing allocation.
Give the worker only an exact range, birth, and immutable input. Retain
range and import custody until terminal completion. A verified body is
not a selected file update. Run the [same-mount and shared-Pool hold](HOSTED-BODY-WAIT.md)
through that mounted path, then repeat the exact failure and matched
OpenZFS gates. No mounted behavior or media format changed on `master`.

| Item | Revision or SHA-256 |
| --- | --- |
| Current carrier base | `2f91270a2` |
| Private runtime and fixtures | `a901ceca485cddb6bf52594bfc568528bf5b6420` |
| Rocq readmission model | `a240e59dbba420cb314914b7e1f78ac5575c15d3` |
| Four retained Linux logs (manifest) | `af664db79a0416dda708ab4bc18824cafd433294a58875d16bea04001357bea1` |
