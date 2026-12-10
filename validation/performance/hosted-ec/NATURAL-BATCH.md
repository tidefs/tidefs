# Natural hosted batches and read saturation

Two ordinary `fsync`s can share a physical append and one selected root, as
shown by the [held-append tests](BATCH-RESULT.md). Without the test hold,
only 40 of 160 `fsync`s in ten successful four-client runs joined a
multi-file hosted append. The owner still selected eight or nine roots
per run. A separate four-reader check encountered `EAGAIN` on the reopened
filesystem; the same media verified exactly with serial reads. The
candidate is not ready to ship.

## Natural batch size

Run the [same workload and media configuration](RESULT.md) on the same
disposable Linux guest, with no ingress interposer or held write. The
instrumented candidate `edbf8469eab71fec33ed73a4972435f53d5693e7` counts
selected groups and times commit phases. Each successful run verified both
2 MiB read passes. These traced runs were not an OpenZFS bracket.

| Successful series | Full `fsync`s | Single-file hosted groups | Two-file groups | Three-file groups | Inline completions |
| --- | ---: | ---: | ---: | ---: | ---: |
| One client, one run | 16 | 16 | 0 | 0 | 0 |
| Four clients, ten runs | 160 | 66 | 14 | 4 | 54 |

No four-file group formed. Across the four-client runs, 106 requests used
hosted staging, including the 40 that shared an append. The 54 inline
completions did not correspond to 54 independent publications: the existing
owner drain also picks up dirty buffers outside the selected prefix. That
makes later `fsync`s clean without routing those files through the hosted
append. Do not equate root count with the explicit batch hit rate.

## Time spent in the owner

Elapsed seconds summed across each of the ten exact four-client runs,
then summarized across runs. Raw member `sync_data`/`sync_all` time is
nested within phase times; do not add it to the other rows.

| Phase | Min | Median | Max |
| --- | ---: | ---: | ---: |
| Root publication | 4.054 | 4.397 | 7.043 |
| Quota table | 0.795 | 1.063 | 1.576 |
| Space accounting | 0.869 | 1.189 | 1.378 |
| Orphan and feature-flag work | 0.962 | 1.552 | 1.890 |
| Final full sync | 0.543 | 0.903 | 1.139 |
| Owner drain of other dirty buffers | 0.183 | 0.679 | 1.372 |
| Raw member sync calls across phases | 3.749 | 5.306 | 6.716 |

In the first two exact traces, each publication accounted for 18 raw
member sync calls, plus three each in quota, space accounting, auxiliary
work, and final sync. Recovery separately reads quota and space counters;
feature flags have their own load path. These calls are not redundant
merely because their keys describe auxiliary state. Any removal or
regrouping needs a recovery proof for the affected consumer and epoch.

## Failed reopen verification

A third original four-client run failed the first read pass on `entry-04`.
The original Python verifier used `Path.read_bytes()` and logged neither
errno nor the returned bytes. That run does not establish a committed-data
mismatch; it is excluded from successful traces, not ignored. The raw
failed trace SHA-256 is
`9058ecd951e7a53c7b55b161066740d446de902c7297b659f9bf5de8745ced1f`.

The follow-up retained disposable media, repeated read-only reopen, and
used `os.read()` without retrying any failed operation. On the fifth
read-only reopen of the retained media, the four-client phase failed on
`entry-03` with `EAGAIN` before receiving any bytes. After another reopen,
serial reads of all sixteen files were exact with the provider and again
with the provider absent. The media were not rewritten between those
checks. The reproducible failure is read admission, not evidence of
corrupt committed bytes. The original run did not retain its media, so
its exact cause is not established. The errno-level trace SHA-256 is
`c35b2495f7e5392ab01557229857558979ea7f98deaa69537ab22cb8d6062a63`.

The candidate FUSE READ path returns `EAGAIN` immediately when two hosted
replies are outstanding. First replace that everyday saturation response
with bounded pending requests feeding the same host read pool, with no
per-mount executor or inline overflow route. Prove a third ordinary read
reaches the kernel channel while two provider operations are held, waits
without a reply, and verifies its bytes after release. Also test cancellation,
close/owner death and cross-Pool capacity before resuming the commit work.
