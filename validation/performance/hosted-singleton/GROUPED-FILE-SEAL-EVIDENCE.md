# Reuse the Pool seal when publishing a grouped file drain

The Pool already verifies persisted leaf bytes and receipts when it
seals a group of small files. The ordinary single-file path can reuse
that evidence in root publication, but the grouped drain discards it.
The trial carries the grouped evidence to the same publication check.
It does not change file close, placement, the member barrier, or which
root recovery selects.

Only an exact plain chunk qualifies. The checked frame must identify the
right inode, file version and chunk, and match the reference length. The
publisher compares the complete manifest reference and the current raw
receipt identity. A mismatch goes through the existing strict read.
Ordinary file reads and recovery still verify their data. The Linux raw
regressions checked clean capacity refusal, exact retry, consumption of
the group evidence at publication, stale receipt rejection, and cold
readback. Rocq checked the existing `RetainedEntryEvidence.v` model. Its
identity equality is an assumption about the Pool observations, not a
proof of the on-disk implementation.

The Linux FUSE pair used one release CLI with instrumentation and fresh
512 MiB singleton loop members. It created and synced 48 empty files,
opened them, and wrote 16 KiB to each. With all file handles still open,
one file `fsync()` took the existing whole-root commit path and grouped
the other 47 buffers. The control bypassed only the transfer of group
evidence; it still reused the first file's individual seal. The trial
reused that seal and all 47 from the group. After the sync returned, the
runner killed the owner before closing the file handles. Read-only reopen
recovered all 48 names and exact payloads in all eight runs. This verifies
the current commit path, not a promise that `fsync()` on one file covers
other files. The cut was a process loss, not a power cut.

| Arm | Reused checks per run | File sync median (ms) | File sync range (ms) |
| --- | ---: | ---: | ---: |
| Control | 1 | 226.7 | 106.2–269.4 |
| Group evidence | 48 | 197.5 | 93.1–265.8 |

Four traced runs per arm establish fewer repeated checks, not a latency
improvement. The ranges overlap, and timing for the earlier 12-file
pair also varied. Keep the runtime off `master`. Compare uninstrumented
commits and sustained throughput against the unchanged path and matched
OpenZFS. This work does not route any request through a shared host lane
or address serial file closes.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Runtime and raw regression | `dd542b92cfc775a6696b756a89c28d70888f2079` |
| CLI probes and mounted fixture | `ba4673d977386f77ac163af64c7a13cf5ae01bdb` |
| CLI and fixture manifest | `e0066ea20f846c5d1597d5d303b95d9e16d620cfa3cee3b0b6fd369205ee8132` |
| Mounted 48-file series | `d4954503fcf5799631f1b58fa2af71356cce601d0ff554f78ca1a12a091ef38e` |
| Linux raw regressions | `54984db43784299993a1b168da71644b6943a407b9365ab31111532e652d807a` |
| Rocq compile and kernel check | `d55cac476e47baa011717ba156138a345db6fceea63f061f3d3b9babb664fa4a` |
| Guest kernel | Linux `7.0.0-44-generic` |


## Reject a bad grouped leaf before selecting the root

A separate Linux FUSE fixture used 12 precreated empty files and an
independently synced guard on a fresh singleton for each run. After an
ordinary file `fsync()` entered the whole-root commit, the fault hook
matched a unique marker in one of the other 11 files. It flipped one
byte in the post-barrier readback buffer before record verification.
The hook did not change the member bytes or bypass the verifier.

| Observation | Control | Group evidence |
| --- | --- | --- |
| No fault | New selector bytes; 12 exact new payloads after reopen | New selector bytes; 12 exact new payloads after reopen |
| Marked leaf readback corrupted | Original sync, retry, sibling sync, and later create returned `EIO` | Original sync, retry, sibling sync, and later create returned `EIO` |
| Read-only reopen after the fault and owner kill | All three selector records unchanged; 12 empty files and exact guard | All three selector records unchanged; 12 empty files and exact guard |

Each fault run consumed the hook once and never reached successful group
seal completion. Read-only reopen did not change the selector records.
This covers detected corruption of a readback observation on the mounted
carrier. It does not cover persistent media damage or a power cut.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Test-only CLI fault hook | `3f0bbd621aab2ef29139180c4f17170b502b6307` |
| Mounted fault fixture | `6441f637d15eb4c35548f4786ee298a03487d68c` |
| CLI and fixture manifest | `873a38da326c56187ed01964362732fb1dc4a392cf627aa904c7e069af6b2a89` |
| Mounted fault matrix | `5384673e58e4a7322c1f7df333a04f4487e83049d372d3de79940af34e0b35de` |
| Guest kernel | Linux `7.0.0-44-generic` |
