# Reuse the unchanged open-unlink index

A mounted raw singleton used to write the same orphan index and placement
receipt on each unrelated dirty sync while an unlinked file remained open.
The Pool owner now skips that write only after a bounded read of the current
payload and receipt confirms the live placement epoch and identical bytes.
The quote caps each stored payload at 4 KiB. No quote, ineligible placement,
or different bytes keeps the existing writer. A read error fails the sync
through the existing post-selection fence. The final barrier, canonical
root selection and reclaim order are unchanged.

## Matched mounted runs

Each arm used a fresh, preallocated 256 MiB singleton on the same disposable
Linux guest and storage. The test kept a 64 KiB unlinked file open and timed
eight replacements of an unrelated file. Each replacement opens with
truncate, writes 64 KiB, calls `fsync`, and closes. Both TideFS arms used
ordinary Linux FUSE. OpenZFS used a native filesystem mount with
`ashift=12`, `recordsize=64K`, compression and atime off, and normal sync
semantics. The three rounds rotated their starting arm. Per-run p95 uses
the nearest rank; with eight replacements, it is the slowest in the run.

| Arm | Run durations (ms) | Median run MiB/s | Median run p95 (ms) |
| --- | --- | ---: | ---: |
| TideFS control | 120.38, 117.64, 117.39 | 4.25 | 15.91 |
| TideFS reuse | 70.67, 70.35, 73.00 | 7.08 | 9.37 |
| OpenZFS | 23.10, 19.25, 22.34 | 22.38 | 3.10 |

Each control run appended eight new index bodies and eight receipts. The
reuse runs appended none during the timed operations. Unlinking a second
open file still appended the changed index in every TideFS run. The records
were identified by their exact body key and by receipt bodies naming that
key. These are counts of physical record births, not hardware flushes.
The improvement applies to this workload; it does not meet the OpenZFS
target or qualify more foreground worker routing.

## Recovery and failure

Both unlinked descriptors returned their original bytes before owner loss.
Read-only and writable imports recovered the exact linked peer and guard.
The CLI reported 262,144 logical bytes before the cut and on read-only
import. Writable import released the orphan charges and reported 131,072
bytes before either name was reused. The OpenZFS arm verified the same
linked data after clean export and read-only import; its recovery procedure
is not the TideFS owner-loss test.

Two more candidate runs injected a positioned-read `EIO` at the previous
index body after the peer write was accepted. `fsync` and retry returned
`EIO`, and neither appended an index body or receipt. After owner loss,
writable import reclaimed the orphan and recovered the selected replacement
and both untouched files. This is a process cut, not a power-loss test.
[UnchangedOrphanIndex.v](../../../proofs/local-root/UnchangedOrphanIndex.v)
checks the exact reuse predicate and refusal rule, not media durability.

## Reproduction pins

Run [the fixture](../../mounted-orphan-index/run.py) as root inside a
private Linux mount namespace with a private `/run` and disposable
scratch mount: `run.py CLI SCRATCH rewrite|reuse|zfs`. For the fault arm,
compile `fail-read.c` in the same fixture directory using
`cc -Wall -Wextra -Werror -fPIC -shared fail-read.c -ldl -o fail-read.so`
and append `--fault /absolute/path/fail-read.so` to `reuse`.

| Input | Revision or SHA-256 |
| --- | --- |
| Source base | `5cbeac8b4a8aedb159be64dc55feda8c6b0a009a` |
| Built runtime change | `44ded9c05365e6b1d9f7509de05e077db42ae2fa` |
| Control CLI | `c6364197d6e49efa2b44987ae93a1fa5b80983cd600e492bc1945fbdfad60910` |
| Candidate CLI | `1e361f23590e8938251826a0704e83a1e4ef15dbbf5bd0f67c6100c268153ea2` |
| Fixture | `37a12183f9028ab75726eea16fdcda3f88dcf7936f8e66dd4f085568c019b45a` |
| Matched runs | `044aa598e7c49f7456591011967802816993ad6bc060879974c3f05157488c45` |
| Fault runs | `c100e32f571d69aca19ec45a612feb8f8796d829ed8544ca287dbdd8d9621055` |
| Linux | `7.0.0-44-generic` |
| OpenZFS CLI and kernel module | `2.2.2-0ubuntu9.5`, `2.4.1-1ubuntu5.1` |
