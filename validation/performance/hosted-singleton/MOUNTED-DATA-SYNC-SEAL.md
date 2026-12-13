# Mounted `fdatasync`: keep the final barrier

Reusing the exact selector seal eliminated a member `fsync` after each
qualified data-only sync in the single-client trace. It did not improve
median throughput at four clients, and file p95 rose from 29.23 to 38.05 ms.
Keep the deployed data-only path unchanged. The trial does not change the
[existing seal reuse for full file `fsync`](NATIVE-SCOPED-FILE-SYNC.md).

## What the candidate changed

Mounted `fdatasync` flushes the inode buffer, checks the content layout,
and publishes the canonical filesystem root. The candidate runs that same
commit. It captures the predecessor before the commit and passes it to the
existing inode barrier check after the filesystem commit tail. The check
requires a fresh root-filesystem selection on the exact quiet raw singleton
frontier. Ineligibility takes the original barrier. Failure of the final
selector reread returns an error and fences live mutation. Directory,
mount, and volume sync paths did not change.

## Matched mounted results

Each run used a fresh, preallocated 512 MiB file-backed singleton in the
same disposable Linux guest. One or four clients wrote sixteen precreated
files, 64 KiB each, with one `fdatasync` per file. Throughput includes the
final directory sync. File p95 covers open, write, `fdatasync`, and close.
Each arm ran three times in rotating order at each client count. All 18
runs read back the exact 1 MiB twice after clean read-only reopen. TideFS
used ordinary local FUSE, without a host worker in this path. OpenZFS used a
native mount with 64 KiB records, BLAKE3, no compression or atime, and normal
sync semantics.

| Clients | Arm | Run MiB/s | Run file p95 (ms) | Median MiB/s | Median p95 (ms) |
| ---: | --- | --- | --- | ---: | ---: |
| 1 | TideFS control | 6.29 / 6.40 / 5.92 | 12.13 / 11.19 / 12.87 | 6.29 | 12.13 |
| 1 | TideFS candidate | 7.16 / 6.07 / 6.43 | 10.19 / 13.05 / 11.67 | 6.43 | 11.67 |
| 1 | OpenZFS | 23.41 / 25.46 / 21.00 | 3.26 / 2.76 / 3.34 | 23.41 | 3.26 |
| 4 | TideFS control | 11.23 / 8.72 / 8.70 | 26.52 / 29.23 / 31.73 | 8.72 | 29.23 |
| 4 | TideFS candidate | 8.62 / 10.24 / 8.37 | 38.05 / 26.73 / 39.60 | 8.62 | 38.05 |
| 4 | OpenZFS | 55.19 / 58.23 / 52.71 | 4.99 / 4.93 / 5.48 | 55.19 | 4.99 |

In separate single-client traces, both TideFS arms issued 80 member
positioned writes and 16 member `fdatasync` calls before the final directory
sync. The control also issued 16 member `fsync` calls; the candidate issued
none. These are syscall counts, not physical flush counts. The small
one-client timing difference does not establish a repeatable gain, and the
four-client result misses both the control and the OpenZFS target.

## Recovery and limits

The clean control and candidate selected and recovered the exact overwrite
and guard. A process cut before the first selector write recovered the
predecessor; a cut before the second recovered the successor. Twice, an
`EIO` injected in the final selector reread failed the original
`fdatasync` and retry. A fresh read-only owner recovered the exact selected
bytes and guard. These are process cuts, not power-loss tests.

`MountedFinalSync.v` checked the existing exact-seal, dirty-frontier, and
failure rules. The lower-level dirty-frontier controls are in the
[full `fsync` evidence](NATIVE-SCOPED-FILE-SYNC.md). This trial did not
inject a dirty tail into the mounted `fdatasync` path, qualify other
layouts, or measure overlap of publisher work across clients. Do not treat
one skipped syscall per commit as a substitute for reducing the number of
serial publication rounds or for proving ordinary foreground progress.

## Reproduction pins

Use the candidate branch's `validation/mounted-data-sync-seal/compare.py`
with `CLI /bin/false / native|zfs 1|4 --files 16` in a private mount
namespace. Set `QA_SCRATCH` to disposable storage and use a private
`/run/tidefs` tmpfs. For the process and error rows, use
`validation/selector-activation/run.py CLI MODE --datasync --scratch SCRATCH`.
The tested modes were `clean`, `cut-first`, `cut-second`, and
`scoped-read-error`. For the timing trace, add `--phase-trace DIR
--sync-stacks` to the comparison; keep it off for timing rows.

| Input | Revision or SHA-256 |
| --- | --- |
| Control source | `2a2a16fae4d2cf74170756930d8606f09a5f2c07` |
| Candidate runtime | `4223f118270ff975aba5454e8e29999785ca73e1` |
| Experiment fixtures | `5bae71a02e6fcc4cd8a1825c08b8f8d1365a3c3e` |
| Control CLI | `4a2728992af8126510e5d3e12b11c48a43d37ce758ed83aa717df9be2f328c72` |
| Candidate CLI | `b289495d2404f64dafd318b803bfd667acc4957dafcc59eb1b9d668deb0396d2` |
| Matched runs | `13849673eeb2fa1e719ac053d194dcd5b344db2291231b3a76d2ac05ab3dba17` |
| Process and fault runs | `5fcb7c0c5c204576eb656aeb4f3b64c10798ab01aa102366cbe43ab3f991f473` |
| Member census | `b53a1a09a785eaae7eddbcdfdd97f759be2f7b685f1158ff9128db9a6af9715f` |
| Linux | `7.0.0-44-generic` |
| OpenZFS CLI and kernel module | `2.2.2-0ubuntu9.5`, `2.4.1-1ubuntu5.1` |
