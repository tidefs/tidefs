# Refill a local filesystem after snapshot rollback

Run as root on an isolated Linux guest with FUSE, Python 3, util-linux and
enough scratch space for two disposable 128 MiB member images. Use an existing
scratch directory outside the checkout and a `tidefsctl` built with the local
FUSE carrier. No existing Pool or block device is used.

```sh
unshare --mount --propagation private python3 -I \
  validation/filesystem-rollback-refill/run.py "$CLI" "$SCRATCH"
```

Each arm creates a fresh Pool and snapshots a synced 128 KiB witness. It
then writes and syncs a 16 MiB file that the snapshot does not contain. The
three arms keep that file, unlink it and sync the directory, or roll back the
mounted filesystem. Each arm exports and starts a fresh owner, verifies the
witness and snapshot, checks whether the later file should exist, waits three
seconds, then writes unique 1 MiB files until `ENOSPC`. The result counts only
files whose `fsync` returned success. The witness is read again after filling.

## Baseline

One six-arm run on `9ea848117`, Linux 6.8.0-147-generic x86-64, used 128 MiB
file-backed members and the default mounted policy. All byte counts are exact.

| Placement | Action | Available after reopen | After three seconds | Synced refill |
| --- | --- | ---: | ---: | ---: |
| Single | Keep | 112,398,336 | 112,398,336 | 105,906,176 |
| Single | Unlink | 112,062,464 | 112,062,464 | 117,440,512 |
| Single | Roll back | 112,381,952 | 112,381,952 | 105,906,176 |
| Mirror | Keep | 112,377,856 | 112,381,952 | 104,857,600 |
| Mirror | Unlink | 112,242,688 | 112,091,136 | 105,906,176 |
| Mirror | Roll back | 112,353,280 | 112,353,280 | 105,906,176 |

The singleton accepted 11 MiB less refill after rollback than after unlink.
Its rollback and keep arms stopped at the same point. The mirror showed no
difference between unlink and rollback at the 1 MiB step size. These results
measure usable refill under this workload, not reclaimed record bytes or a
bound on reclamation latency. `statvfs` alone did not expose the singleton gap.

CLI SHA-256: `fdd30c70463fc624a307830028d37c3776600acf5347c537845c25e86a8cc487`.
Six-arm log SHA-256: `13aaf543bbb40e5b9ba6714c320f528bb9b1e3832d422a54c8193d37e588adf9`.

## Matched singleton result

On `6fb7305e4` and that same source plus the rollback queue change, the
singleton results were:

| Action | Parent synced refill | Candidate synced refill |
| --- | ---: | ---: |
| Keep | 105,906,176 | 105,906,176 |
| Unlink | 116,391,936 | 116,391,936 |
| Roll back | 105,906,176 | 116,391,936 |

The candidate recovered the 10 MiB refill gap in this paired run. Its
rollback and unlink arms also reported the same available bytes after
reopen: 112,062,464. The witness and snapshot checks passed in all arms.
The separate checkpoint test found the new queue after a cold read-only
reopen, verified a later snapshot after a reclaim attempt, and confirmed
that a prepublication I/O failure left the old root and queue unchanged.

The paired refill result covers root filesystems on single raw members with
deduplication disabled when the full payload difference fits the existing
bounded checkpoint. A separate mirror test verifies that a complete raw
two-member mirror selects that bounded queue with the replacement root. It
does not establish any mirror refill gain. Larger differences and destroyed
named filesystems are outside these results.

Paired log SHA-256:

| Build | Log |
| --- | --- |
| Parent | `9b80c4f5dc1bdcdbc0a1dfbd5aec0f50477cc7e99926412a946b475bcaf8d12f` |
| Candidate | `8a795d45e65f9a8a26684bc20899ab57070dd66d7e78c43a4010de390ed6db9d` |

## Named filesystem on a singleton

Add `--named --copies 1` to exercise a mounted child filesystem and refill
from its parent after a cold reopen. The runner checks both witnesses, scrubs
the child snapshot, and counts an arm only after the final export succeeds.
It retries only the explicit FUSE carrier-draining refusal during named
exports. All other export failures invalidate the arm.

On Linux 6.8.0-147-generic x86-64, the parent build (`97abdf1b2`) and the
same source with named rollback queue selection (`50fd43701`) each synced
**105,906,176 bytes (101 MiB)** of refill in all three arms. Both witnesses
remained exact and the child snapshot scrub passed in every arm.

| Child action | Parent available after reopen | Fixed build available after reopen |
| --- | ---: | ---: |
| Keep | 112,160,768 | 112,160,768 |
| Unlink | 112,066,560 | 112,062,464 |
| Roll back | 112,144,384 | 112,070,656 |

The selected queue survives reopen, but this comparison did not show more
usable space when refilling from the parent, even for unlink. It does not
measure long-term reclaim or explain where the allocation remains charged.

| Build | Log SHA-256 |
| --- | --- |
| Parent | `e3ded3cfdb0706ccc887f73df1e5e93ce9ebda8fcef779e93abe60ce77c7e38b` |
| Candidate | `6f7190fcfeab3fbfcecf96cacfd712258a3c895c17034f9e9c3079ceec2afe75` |

### After child idle scheduling

The same six-arm comparison on `74ca2b2c9` and that source with the child
idle scheduler change (`08b7bb36c`) again synced **105,906,176 bytes
(101 MiB)** in every arm. Both witnesses stayed exact, the retained child
snapshot passed scrub, and both exports completed in every arm.

| Child action | Parent build after three seconds (bytes) | Child idle enabled after three seconds (bytes) |
| --- | ---: | ---: |
| Keep | 112,160,768 | 112,160,768 |
| Unlink | 112,066,560 | 112,041,984 |
| Roll back | 112,066,560 | 112,037,888 |

The separate receipt test proves that an attached child's worker can retire
the discarded layout. This refill run does not show a gain at 1 MiB
granularity, and it did not inspect the receipts for the 16 MiB fixture.
It cannot tell whether that payload was still being processed or whether
its former space was not available to the parent writer.

| Build | Log SHA-256 |
| --- | --- |
| Parent | `f9027cad85d0d80c3eae2e24aec008ac28c7f67d8cea1b79c48c036207ca207e` |
| Child idle enabled | `d8c0bfe9356eec24d7b848ce04ed90286a8f0dd35ef06b481430bc63622c4d1c` |

### Refill after verifying that reclaim finished

With `08b7bb36c` on the same Linux singleton, the parent synced 113 MiB
after the child's discarded file was fully retired, versus 101 MiB when
keeping the file. Both unlink and rollback reached 113 MiB. Both witnesses
stayed exact, and the retained child snapshot passed scrub.

The probe captured the 16 MiB file's original layout and 128 chunk receipts
before the action. At each cut, it cleanly exported the Pool, checked those
exact receipts and queue entries through a read-only reopen, and imported
the Pool again for the next interval. The table counts original receipts
still present in the run that verified retirement before refill.

| Cut | Keep | Unlink | Roll back |
| --- | ---: | ---: | ---: |
| Before action | 129 | 129 | 129 |
| After action and export | 129 | 129 | 129 |
| After 3 seconds idle and export | 129 | 113 | 113 |
| After another 12 seconds idle and export | 129 | 35 | 34 |
| After another 20 seconds idle and export | 129 | 0 | 0 |
| Synced refill (bytes) | 105,906,176 | 118,489,088 | 118,489,088 |

In both removal arms, the pending entries matched the remaining original
receipts at every post-action cut. Before refill, neither the payload nor
the receipt had a live raw slot for any of the 129 keys. The idle periods
were separated by export and reopen. This run measures usable space in the
fixture, not a drain deadline or the full allocator cost of the 16 MiB file.

An earlier instrumented run started filling after the 12-second interval,
with 36 unlink and 33 rollback receipts still present. It synced 109 MiB
after unlink and 108 MiB after rollback. Neither arm had any of the original
receipts after refill. Log SHA-256: `406b16c2b094d89ddff969e9315b7523f94f1571603810a7361e8b28ee3562af`
(partial drain before refill) and `febbec3564a473213f274645e90cf263936b30a158d5a2115361d64305e6e892`
(complete drain before refill).

## Named filesystem on a complete mirror

The named mirror comparison used two 128 MiB raw members, the same
16 MiB file and witnesses, and Linux 6.8.0-147-generic x86-64. The parent
build (`tidefs@5723cba13`) and the same source with child idle rotation
(`tidefs@415d63a2c`) each synced 105,906,176 bytes (101 MiB) in every arm.
Both witnesses stayed exact and the retained snapshot passed scrub.

Each of the file's 129 original receipts named two targets. The table shows
how many remained after each clean export and read-only inspection. The
keep arms retained all 129 throughout.

| Cut | Parent unlink | Parent rollback | Child idle unlink | Child idle rollback |
| --- | ---: | ---: | ---: | ---: |
| After the action | 129 | 129 | 129 | 129 |
| After 3 seconds idle | 129 | 129 | 113 | 113 |
| After another 12 seconds idle | 129 | 129 | 53 | 36 |
| After another 35 seconds idle, before refill | 129 | 129 | 0 | 0 |
| After refill and export | 0 | 0 | 0 | 0 |

With child idle rotation, the selected queue no longer named any of the
129 keys before refill, and the primary member had no live slots for their
payloads or receipts. Without rotation, the receipts disappeared by the
post-refill inspection, but those queue entries were still present.

Unlike the singleton, the mirror showed no refill gain even when the
original receipts disappeared before refill. The absence of receipts and
live primary slots does not show whether physical ranges on both members
can be reused, or why this workload reached `ENOSPC`.

| Build | Log SHA-256 |
| --- | --- |
| Parent | `b259410a61a1c08252d8037933a0012ab5b49c34553af6ced3115503192bd1de` |
| Child idle enabled | `60f699dc7937db273f25331d6a691ea792200bc1f59ae4a8c2c8c5e2e14e74f6` |

### Both member inventories and the refill boundary

On Linux `6.8.0-147-generic`, the unchanged three-second runner at
`3e9d07b314` again synced 101 MiB in all three arms. A second run on the same
CLI added clean export and read-only inspection after the action and each
of three additional idle periods (3, 12, and 35 seconds). It captured the
16 MiB file's exact descriptor and 128 chunk keys before the action. Every
probe left both member hashes and modification times unchanged.

| Child action | Original payload slots on each member before refill | Live payload bytes per member before refill | Cold Pool append credit before refill (bytes) | Synced parent refill (MiB) | Live `pool status` available at refusal (bytes) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Keep | 129 | 17,096,004 | 112,129,059 | 101 | 260,912 |
| Roll back | 0 | 342,423 | 111,711,545 | 101 | 12,609 |
| Unlink | 0 | 343,317 | 111,710,643 | 110 | 826,545 |

Both removal arms started with 129 exact two-target receipts and payload
slots on both members. Rollback had 113, 35, then zero after each idle
period; unlink had 113, 51, then zero. The keep arm retained all 129.
Rollback released the file's live payload on both members without growing
the available append credit. Unlink started refill with almost the same
append credit as rollback but accepted nine more synced files. All three
arms stopped at the write, not at `fsync`; both seed witnesses and the
retained snapshot were verified before refill, and every synced refill
file and the parent witness matched after a fresh read-only import.

The credit is the Pool's bound on new data in the selected append windows,
not the sum of unused physical bytes. Its cold value after final export
was 184,828 bytes for keep, zero for rollback, and 741,677 for unlink. The
two removal arms demonstrate that absence of the discarded file does not
predict capacity later in refill. This single ordered run does not show
which inventory switch or intervening obligations account for the unlink
gain. It does not qualify a latency, reclaim deadline, or power-loss result.

| Artifact | SHA-256 |
| --- | --- |
| Exact CLI | `9ffc1f4c95db0ab42dbef3aad0f59e8acdc0474c21a501aa6dd147347990068c` |
| Original runner log | `5a785906baae4222b93c0b037262bdd22cfe5c01a4996bf16a19b7d623010ff5` |
| Two-member inspection log | `ce46749044250ce3b981d54df383ee6d30fe9e7c13d17aaadee8d525baf5abda` |

### Reverse order and append-window trace

Repeat the same 3/12/35-second idle cuts on `261e4843e8` with Linux
`6.8.0-147-generic`, Rust 1.88.0, and two 128 MiB regular-file members.
The stock run used unlink, rollback, then keep. A separate build of the
same source added diagnostics and ran keep, rollback, then unlink.
Before refill, both removal arms in both runs had zero of the original
129 receipts and zero of their payload slots on either member. Keep
retained all 129. Every synced refill file matched after read-only reopen.

| Child action | Stock pre-refill credit (bytes) | Stock synced parent refill (MiB) | Traced pre-refill credit (bytes) | Traced synced parent refill (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Keep | 112,133,341 | 101 | 112,129,041 | 101 |
| Roll back | 111,709,187 | 101 | 111,711,103 | 101 |
| Unlink | 111,715,330 | 110 | 111,717,556 | 101 |

In the traced run, all three arms refused the write for file 101
(zero-based) at the filesystem payload capacity check. The priced request
was 1,058,023 bytes, with zero other payload claims. The two members in
each arm agreed on the range and cursor. All stayed in serial epoch 0:
the range start advanced, but the end stayed at byte 133,955,584 and no
inventory checkpoint switched during refill. The remaining bytes include
space unavailable for the next data grant; they are not append credit.

| Child action | Cursor before refill (bytes) | Cursor at refusal (bytes) | Raw tail at refusal, per member (bytes) | Available for the data grant (bytes) |
| --- | ---: | ---: | ---: | ---: |
| Keep | 17,648,982 | 129,521,204 | 4,434,380 | 256,819 |
| Roll back | 18,066,920 | 129,773,124 | 4,182,460 | 4,899 |
| Unlink | 18,060,467 | 129,760,576 | 4,195,008 | 17,447 |

Stock reproduced the earlier 9 MiB difference in the opposite order;
the trace explains the shared 101 MiB boundary, not the 110 MiB outcome.
After stock unlink refilled 110 MiB, the live payload per member was
119,260,717 bytes and cold append credit was 736,637 bytes. Neither a
selected window switch in that arm nor a comparable difference in append
cost was observed directly. The traced and stock runs also differed in
arm order, and do not establish that tracing caused the difference.
No planner or reserve change follows from this comparison.

| Artifact | SHA-256 |
| --- | --- |
| Stock CLI | `4659dd482765a10684aa3123d1fe75beedb6ca62a5d1c29eca8891f82e478332` |
| Stock log | `17ca7bd6790a366010949328144cc24e3f17a9795fbcedae1d6d25f365f29d3a` |
| Traced CLI | `561fdd4a8f22ef82d639eb09ce53c8ca391218854d5f5f73acc3ceb8963debc4` |
| Traced export observations | `ef27d96e67e1e75475fe3599f857996786e23032e99b8c23dc7d8cc00eb4555d` |
| Evidence bundle (runners, diagnostics, build and owner logs) | `46087884bc9118da063e15f8c5cd10af89ab3e519d1dfa73f423474cfaf72a89` |

### Exported stock windows at the 101 MiB boundary

The unmodified `261e4843e8` owner ran the same Linux 6.8.0-147-generic
fixture and 3/12/35-second idle cuts. A separately built read-only probe
reported the selected range and replayed cursor only after export.
Every inspection preserved both member hashes and modification times.
After refill, every synced file matched on read-only reopen.

All three arms synced 101 MiB, as did two additional unlink runs.
Both members agreed on each range and cursor in all five runs. At every
exported cut they were at serial epoch 0, with the same end at byte
133,955,584. Before refill both removal arms had zero of the 129 original
receipts and zero payload slots on either member; keep retained all 129.

| Child action | Cursor before refill (bytes) | Range start after refill (bytes) | Cursor after refill (bytes) | Cold append credit after refill (bytes) |
| --- | ---: | ---: | ---: | ---: |
| Keep | 17,648,676 | 123,715,584 | 129,597,656 | 180,367 |
| Roll back | 18,060,229 | 124,018,688 | 129,836,518 | 0 |
| Unlink | 18,069,722 | 124,026,880 | 129,845,928 | 0 |

The extra unlink runs ended at cursors 129,862,842 and 129,843,815, with
no cold append credit. The 101 MiB result occurs without any live-owner
instrumentation. The earlier 110 MiB unlink runs are still unexplained:
none of these read-only range captures followed a 110 MiB run. Do not
infer a live-owner logging effect, an inventory switch in the longer
runs, or a need to change the reserve from this comparison.

| Artifact | SHA-256 |
| --- | --- |
| Stock CLI | `5e06a1beda8a2f0240949003a7a976b92deaeadddcb02e428561dc303d6063af` |
| Export-only probe | `7bb4f5d3fac659bf6337d3165849bc81b2c4d0a2ed00dd8f079714885c554f4b` |
| Three-arm log | `e756202a5db2b0e060d1329722ee6ba974ecc7b0c27aa2db866fbdef1aa3a386` |
| Unlink repeat 1 log | `06658a5162d35f9ad2c22dfd722bd5fda962c07ef4dda52c182e58b98b9e1651` |
| Unlink repeat 2 log | `c2ff3bae4e13316f92d7375a891ff0b01f116412ca3ccdf0922cb2b8cdb05b93` |
| Evidence bundle (runners, probe, build and observation logs) | `5b662b0bcae806788aa87f0dfd291a6023e43c645be1cd75a0897cc61df3c308` |
