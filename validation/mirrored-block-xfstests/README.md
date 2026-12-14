# Timed ext4 recovery over mirrored block devices

Compare pinned xfstests `generic/047` (fsync before filesystem shutdown) and
`generic/057` (fsync before dm-flakey journal replay). Both format and run
ext4 on the scratch device, so the variable is the block carrier: a TideFS
ordinary named ublk volume or an OpenZFS zvol. These rows do not test TideFS
FUSE or the native mount, and are not whole-guest crash cuts.

Use a dedicated Linux QA guest with ublk, ZFS, ext4 and dm-flakey. Do not run
other storage tests, VMs or builds in the timed window: the upstream row uses
the fixed `flakey-test` mapping. Use a private `/dev/shm/tfs-timed-block-*`
directory with at least 3 GiB free after building the inputs. Stage it as
root so login-session cleanup cannot remove user-owned inputs between the
pilot and measured runs. Put the installed CLI in `bin/tidefsctl` and a
built, clean xfstests `v2023.05.14` checkout
(`33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce`) in `xfstests` under that directory.
The rows and expected outputs are unchanged upstream inputs. From this checkout:

```sh
sudo unshare --mount --propagation private /bin/bash \
  validation/mirrored-block-xfstests/run.sh "$SCRATCH" pilot
sudo unshare --mount --propagation private /bin/bash \
  validation/mirrored-block-xfstests/run.sh "$SCRATCH" timed
```

Each case provisions two new fully allocated 1 GiB loop partitions, a 256 MiB
scratch volume and a fresh ext4 test device on a third loop. The ZFS baseline
uses a mirror with `ashift=12`, 4 KiB volume blocks, checksums and `sync=standard`,
without compression or dedup. Both use ext4 with eager initialization and
`nodiscard` at format time. `TIMING_NS` gives run, carrier, row, upstream runner
elapsed time and final drain (including an exported-device `fsync`). Count a
case only with `ROW_PASS` and `CASE_EXIT` 0. Exclude pilots. Take the median
of each row, and separately the median of each trial's sum. Each ratio must
be at most 1.25×. Tmpfs-backed loops match the two paths but do not validate
physical media power loss or substitute for sustained throughput/p95 parity.

## December 12, 2026 result

All 12 measured cases passed against the pinned output. Each row and the
aggregate met the 1.25× elapsed-time limit. Times include the final drain;
volume/test-device setup and clean teardown are outside the timed interval.

| Row | Zvol trials (s) | Zvol median (s) | Ublk trials (s) | Ublk median (s) | Ublk/zvol |
| --- | ---: | ---: | ---: | ---: | ---: |
| `generic/047` | 21.208 / 19.700 / 18.971 | 19.700 | 25.981 / 21.138 / 22.703 | 22.703 | 1.152× |
| `generic/057` | 1.778 / 1.975 / 1.590 | 1.778 | 1.039 / 1.030 / 1.567 | 1.039 | 0.584× |
| Both rows | 22.987 / 21.675 / 20.560 | 21.675 | 27.019 / 22.167 / 24.270 | 24.270 | 1.120× |

- TideFS source `4ee2b97587b2df8ad866943679f5d5569260b017`;
  CLI built with Rust 1.88.0 using `cargo build --locked --offline --release -p tidefsctl --features block-volume`.
  CLI SHA-256: `4f5f1576fa847c3fc6528b91b634f9fd96257f0f433bfa90e94e2c1b2d100144`.
- Kernel `7.0.0-44-generic`, ZFS userspace `2.2.2-0ubuntu9.5`, ZFS module
  `2.4.1-1ubuntu5.1`, and mke2fs `1.47.0`; same guest for both carriers.
- Complete run log SHA-256: `52e37d598794445510b6a968411895235eaae582f01b7d33fa66f7ad1f94f846`.
  This source predates the off-lock mirrored FLUSH packing change; qualify
  that or any publication change on its own affected revision.

## December 13, 2026 integrated retest

All 12 measured recovery cases matched the pinned expected output and
cleaned up. `generic/057` met the 1.25× elapsed-time limit; `generic/047`
and the aggregate did not. Times include final drain. The gate remains
unmet on this revision.

| Row | Zvol trials (s) | Zvol median (s) | Ublk trials (s) | Ublk median (s) | Ublk/zvol |
| --- | ---: | ---: | ---: | ---: | ---: |
| generic/047 | 346.420 / 19.787 / 19.062 | 19.787 | 212.609 / 26.175 / 25.003 | 26.175 | 1.323× |
| generic/057 | 21.888 / 1.288 / 1.289 | 1.289 | 1.217 / 1.201 / 1.162 | 1.201 | 0.932× |
| Both rows | 368.308 / 21.076 / 20.351 | 21.076 | 213.826 / 27.375 / 26.165 | 27.375 | 1.299× |

The QA guest recorded 28% CPU steal across the run, not separately per
case. The first round was much slower on both carriers. Both later
`generic/047` pairs also exceeded the limit (1.323× and 1.312×). The run
does not isolate a cause or measure physical power-loss behavior.

- TideFS source `159e8bde3ee4bd84ac1f23e51681f1ab75d3fd37`. Built with
  Rust 1.88.0 using `cargo build --locked --offline --release -p tidefsctl --features block-volume`.
  CLI SHA-256: `6464ebc16d8a8b08c3f430f1f5fbb2fa5831d8a18489009db6ca5e82267f1d3b`.
- Kernel `7.0.0-44-generic`, ZFS userspace `2.2.2-0ubuntu9.5`, ZFS module
  `2.4.1-1ubuntu5.1`, and mke2fs `1.47.0`; same guest for both carriers.
- Complete measured log SHA-256:
  `32bf9441af80d05eaddb988423cf20603cc5df53dd9980049dbf4cadf115687b`.

## Same-host check of the `047` gap

All nine runs passed the unchanged `generic/047` and clean teardown. We
rebuilt both TideFS revisions with Rust 1.88.0 and compared them with the
same kernel, pinned xfstests and two-loop-member geometry as the retest.
The diagnostic runner alternated the TideFS order and sampled both whole
loop devices before the row and after final drain.

| Arm | Elapsed including drain (s), rounds 1 / 2 / 3 | Completed flushes per member, rounds 1 / 2 / 3 |
| --- | ---: | ---: |
| Zvol | 29.026 / 26.535 / 26.452 | 2,154 / 2,153 / 2,154 |
| TideFS `4ee2b9758` | 37.901 / 61.078 / 28.865 | 4,429 / 4,432 / 4,430 |
| TideFS `159e8bde3` | 46.573 / 43.287 / 28.421 | 4,435 / 4,432 / 4,412 |

Within each round the TideFS builds differed by at most 18 flushes, 26
writes and 384 written sectors per member (all below 0.5%). The slower
TideFS build changed between rounds. In round 3 both TideFS cases had
less than 0.3% guest CPU steal and ran within 1.10× the zvol time. The
counters do not explain where the time went, and these are loop-device
requests rather than physical flushes. This single-row diagnostic does
not replace the two-row timed gate or the sustained OpenZFS comparison.

- Rebuilt `4ee2b9758` CLI SHA-256:
  `9376104255d0cb726234d25ac41d8deef9af44a87456096ccb3acbc73b69aa08`.
  The `159e8bde3` CLI was the same binary as in the integrated retest above.
- Complete diagnostic log SHA-256:
  `3878a8dc170dcb89723cf7a1a11599fe74b358b434b58412f338680b5ed5fb31`.

## Two-row repeat with low CPU steal

The complete unchanged runner repeated both rows on the same
`159e8bde3` CLI, kernel and pinned inputs as the integrated retest. All
12 cases passed recovery and teardown. At 0.062% aggregate guest CPU
steal, `generic/047` and the combined time still missed the 1.25× limit.
The earlier single-row diagnostic did not predict the full result.

| Row | Zvol trials (s) | Zvol median (s) | Ublk trials (s) | Ublk median (s) | Ublk/zvol |
| --- | ---: | ---: | ---: | ---: | ---: |
| `generic/047` | 17.263 / 15.935 / 15.660 | 15.935 | 21.603 / 20.978 / 20.232 | 20.978 | 1.317× |
| `generic/057` | 1.255 / 1.122 / 1.094 | 1.122 | 1.060 / 1.004 / 1.034 | 1.034 | 0.921× |
| Both rows | 18.517 / 17.057 / 16.754 | 17.057 | 22.663 / 21.982 / 21.266 | 21.982 | 1.289× |

Complete measured log SHA-256:
`3548979f2232294a74d8c5977f4f8d3cbf5cdcf0a76c1dd8491e474306e85799`.


## Where `generic/047` spends its time

Two pairs with kernel tracing ran the unchanged `generic/047` on the same
`159e8bde3` executable, pinned xfstests, kernel and loop setup as above.
The order was zvol then ublk in round 1 and the reverse in round 2. All
four matched the pinned expected output and passed teardown.

| Arm | Time in 999 ext4 file syncs (s) | Journal commit overlap (s) | Member request overlap (s) | Member flush overlap (s) |
| --- | ---: | ---: | ---: | ---: |
| Round 1 zvol | 1.823 | 1.438 | 0.533 | 0.129 |
| Round 1 ublk | 7.119 | 6.608 | 0.917 | 0.318 |
| Round 2 zvol | 1.311 | 1.053 | 0.388 | 0.098 |
| Round 2 ublk | 5.844 | 5.466 | 0.785 | 0.278 |

Both carriers saw 999 32 KiB data writes and 999 4 KiB metadata writes
with both preflush and force unit access in that phase. Each TideFS loop
member issued 4,418 flush requests across the row and drain versus
2,149–2,152 on zvol. The parser matched all reported loop requests from
issue to completion, then intersected their union across both members
with the 999 nonoverlapping ext4 sync windows. The journal and block
intervals can overlap. These are elapsed times on tmpfs-backed devices,
not physical media times. Work waiting to issue is not counted as a
member request, and the rest of the interval is not necessarily CPU time.

A separate run traced the unmodified ELF with entry and return probes.
Each of the 999 file syncs enclosed two adapter barrier calls. In 987
file syncs both calls entered the ordinary mirrored prepare and select;
11 entered it once and one did not. The 1,998 adapter calls covered
4.766 of 5.642 seconds in ext4 file sync. Prepare and select accounted
for 1.571 and 0.959 seconds of that time. A heavier follow-up captured
both adapter calls again for each file sync but was too slow to compare
as a timing sample. Its nested checks for predecessor, successor and
root composition did not account for the rest of the publisher time.
Keep the durability edges. These traces did not change writes or
acknowledgements, run `generic/057`, or qualify the timed gate.

| Evidence | SHA-256 |
| --- | --- |
| Four-arm kernel trace analysis | `06d2d11a80130e1b1b82e50c7b94fb4008c78ed982e81cb4b7e2eb8b53f9d166` |
| Publisher trace analysis | `57999bcfb70f9acb00307f3a321a1c3603d1714fb3adb3ab7cd94f528e3cda85` |
| Follow-up run and nested trace analysis | `a4e809f952daca07d4f35586f2e22fdddf0d60be70d9282d57f4cc990236b1ba` |


### Inside the dependency batch

Four additional ublk-only runs used a fresh `37231b5be` build with
Rust 1.88.0 and the same pinned `generic/047` inputs, kernel and geometry.
All four passed recovery and teardown, with no dropped trace events.
In the first run, the 999 file syncs enclosed 4.457 seconds in shared
dependency batches. Prepare and select took 2.689 of those seconds. Root
funding, predecessor verification, and final root bookkeeping took
0.114, 0.047, and 0.020 seconds in the same trace; those checks are not
where the remaining batch time went.

Two runs that probed the per-object append counted 9,956 and 9,952
calls inside shared batches during file sync, taking 1.564 and 1.554
seconds respectively. Those calls stage payloads and receipts for the
later prepare barrier. The second probe also traced sleep syscalls and
found none nested in the append calls. In a separate run with deeper
probes, 10,032 per-object appends issued 40,128 raw record appends:
one payload and one receipt on each member. The extra probes add overhead;
use the counts, not that run's timings, to identify the work. None of
these runs measures a speedup or qualifies the timed gate.

| Evidence | SHA-256 |
| --- | --- |
| Fresh `tidefsctl` | `5b4b6274cb3a39f746d35b42bee28f558f03480b84063a8ca308f382ec3dd0f3` |
| Shared admission and return | `5500e94574de2d4f2c3c5a4b5680ef9b4c901f28bae46d1052e4266991d45fb1` |
| Dependency batch | `cd37fe3ae57783d6a7ab6ca821797a2dd4305ce8883a63bc758325c7966b83c2` |
| Dependency sleep attribution | `2387d3e4e767498db5e48a5e38dd400b70fed4e7a0146b6dc39a5b7b7444c9a1` |
| Raw append counts | `a7fb3005738a2cfb319098030634c329527a1fb8fdb64589df7745c57e897af6` |

### Repeated canonical receipt reads

A diagnostic trace on `tidefs/tidefs@66c2fac7b` matched the reads of both
members' prepared receipts before selection and again when each member
began selection. For all 1,982 shared selections within the 999 file
syncs in `generic/047`, the two passes used the same file descriptors,
offsets, and byte counts. The second pass covered 3,964 receipts.

The union of the second receipt-read functions and the entire roster
target check was 0.139 s inside the measured file syncs. This includes
more than just duplicate reads, yet the last quiet run needed 1.06 s.
The post-selection receipt verification is a separate check and is not
in the 0.139 s. The trace recorded syscalls, not physical media access,
and sampled one ext4 run on Linux `7.0.0-44-generic`. The xfstest row
and final drain passed; this was not a timing acceptance run. No runtime
or verification rule changed.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `83a839fe3f5c377975fb3b0d335dc8de4af3b8a316992e634539ca1cdd55760a` |
| Trace (464,413 events, no drops) | `41be199c158544643c1da03cfd7d3652dec777ef2d1dfc6e215c2bb7c2acd143` |
| Analysis | `d4932aaa9ce1abaf70545445e6eb389906d91d8db5a973833cb40eba2a3f9763` |

## Before the ordered journal commit

In the four matched block traces above, all 999 file syncs in each arm
queued their 32 KiB workload write after entering the call. None of
those workload writes reached the device between file syncs. Each call
also queued one 4 KiB journal commit bio with preflush and FUA, after
the ordinary journal writes. Time from data bio submission to journal
commit bio submission is an optimistic interval for overlapping new
work. It starts before the adapter has the data and the final preflush
dependency does not arrive until the journal writes are submitted.

| Trace | Data bio to commit bio, total | Last ordinary journal bio to commit bio, total | Commit bio to file sync exit, total |
| --- | ---: | ---: | ---: |
| ublk, pair 1 | 0.737 s | 0.267 s | 6.338 s |
| zvol, pair 1 | 0.632 s | 0.220 s | 1.149 s |
| ublk, pair 2 | 0.557 s | 0.220 s | 5.257 s |
| zvol, pair 2 | 0.433 s | 0.151 s | 0.851 s |

Even the wider observed windows fall short of the 1.059 seconds that
`generic/047` needed in the quiet timed comparison. They are queue
submission intervals, not a measured improvement or a bound on a
redesigned workload. Moving work onto the serial write path instead of
actually overlapping it is not a reduction in end-to-end time. Do not
change acknowledgement or remove either Pool durability stage to use
these windows. Analysis output SHA-256:
`3274d69ccefd188d5ede8c23c94ce62d1965472a34852d38121e91d79922c2be`.

## December 14, 2026 contended repeat

On `tidefs/tidefs@7ac8c316a`, all 12 measured cases matched the pinned
outputs and passed teardown. The pilot is excluded and times include
final drain. The QA guest lost 17.021% of CPU time to host contention
over the measured window. The OpenZFS `generic/047` runs ranged from
25 to 108 seconds. The ratios below do not qualify the timing gate.

| Row | Zvol trials (s) | Zvol median (s) | Ublk trials (s) | Ublk median (s) | Ublk/zvol |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `generic/047` | 25.067 / 108.306 / 51.039 | 51.039 | 37.621 / 44.424 / 32.955 | 37.621 | 0.737× |
| `generic/057` | 1.810 / 2.529 / 1.817 | 1.817 | 1.590 / 10.625 / 1.381 | 1.590 | 0.875× |
| Both rows | 26.877 / 110.835 / 52.856 | 52.856 | 39.211 / 55.050 / 34.336 | 39.211 | 0.742× |

- Source: `7ac8c316a5148769dcdd8c90cfcfa44eef873892`.
- Optimized CLI SHA-256: `5095e7358c0899d9504c77a74d5849447cb43a59083a9633c6d5a4d8b9e37bd8`.
- Kernel `7.0.0-44-generic`, ZFS module `2.4.1-1ubuntu5.1`, and ZFS
  userspace `2.2.2-0ubuntu9.5`; both carriers used tmpfs-backed loops.
- Pilot and measured log SHA-256: `60f35b3810f4adfca2c28bc466343bd26c915b69e79fe2fc9cdfd8fb96774de1`.
