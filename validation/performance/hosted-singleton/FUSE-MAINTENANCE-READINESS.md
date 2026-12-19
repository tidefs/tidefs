# A queued FUSE request is visible before dispatch

On the existing mount, a zero-timeout poll can distinguish a quiet
channel from one already readable. It cannot certify idle service or
authorize maintenance on another carrier.

Two trials used ordinary Linux FUSE on `7.0.0-44-generic`, a fresh
private mount namespace and one disposable 128 MiB file-backed Pool per
trial. The unmodified optimized CLI was built from `tidefs/tidefs@c271f6549`.
Each trial seeded and synced two files, then exported before probing.
The private harness used `pidfd_getfd` to inspect one of the owner's
existing FUSE descriptors without reading or writing it. This was a
test technique, not a proposed dependency or permission for the mount.

On the first and second imports, the probe stopped the owner, checked
for no readable event, and started a reader on a name not yet requested
on that mount. Both poll samples reported `POLLIN` while the reader
remained blocked. Resuming the owner returned the exact file bytes.
A clean export disconnected the old channel; the retained test handle
reported `POLLERR` both before and after the next import. In these trials
both mounts reported the same numeric connection ID despite that change.
Both trials exported cleanly after the second read.

This verifies the readiness signal and attachment boundary, not the
admission path. The probe stopped the entire owner; it did not hold
an ordinary maintenance slice or measure latency. To qualify a change,
hold the real receiver before dequeue but leave the scheduler runnable.
Require that a readable request prevents a new optional tick and spends
no tick budget, and that the same work resumes when demand clears on
the current channel. Repeat across root replacement and with an
unavailable probe. Compare fixed offered I/O, missed offers and exact
reopen, and account for work deferred to later maintenance or export.

| Artifact | SHA-256 |
| --- | --- |
| CLI | `a8a27164d64d576548103e2d3344c1df71203393588ce05c00da685907a5b004` |
| Private probe | `52711ed5d94da910bcacc71c6be8acd9b7f9526e1e100ce39a3e2c924c154115` |
| Two-trial log | `72aecd20343a617ea2ba0d432cab6ebfbf3f946ca19839508e21a47f9eb7d5bf` |

## The private scheduler pilot defers before dispatch

On the same Linux kernel, the pilot held only the FUSE receiver before
its next dequeue. The live scheduler kept running. It sampled the
current writable root's channel after planning and before dispatching
an armed test service. The control recorded the same sample but did not
act on it. Run order was control, veto, veto, control, each with a fresh
file-backed Pool and private mount namespace.

| State at the scheduler sample | Control, two runs | Veto, two runs |
| --- | --- | --- |
| Request queued on the initial root | Test tick ran while the request waited | Two successive samples deferred the tick; it ran after request completion |
| Root detached, same Pool owner | Test tick ran | No current channel; the test tick did not run |
| Request queued on the replacement root | Test tick ran while the request waited | Two successive samples deferred the tick; it ran after request completion |

Both root attachments served exact bytes in all four runs. Each run
exported cleanly and reopened both files read-only. The replacement
root served under the same owner, and Linux reused the numeric connection
ID. The probe borrowed the current session from the live mount inventory
rather than retaining a descriptor across detach. Twelve focused scheduler
tests also passed.

The test service witnesses admission, not durable reclaim. This trial
did not measure a real retirement backlog, request latency, or the cost
of moving work to later ticks or export. It also did not cover multiple
active carriers or a roster change between sampling and issue. Keep the
release behavior unchanged until a matched run shows a useful foreground
benefit without pushing required work out of its service window.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Private pilot source | `tidefs/tidefs@9556ce8be` |
| Diff against `tidefs/tidefs@e8ab4f4a3` | `c9a0de0abec2bb1ec593669fa9b85969b8b26d4fcabe4b2588da3055f5347578` |
| Optimized pilot CLI | `6f409726b16058ca133dc787aa31ac5504451807f62a3da8299a7987dfe1d5c6` |
| Fixture | `85067b69d907b86b8b274da6b1cac2b5310ab556047f1894327e3db47e91e3bd` |
| Four-run log | `d733e429bf9fdcaae7d5b44746aa76521b073f26960852d19163c73c344505d8` |

## The gate did not improve the mixed reclaim workload

Keep the gate private. Real idle reclaim planning overlapped foreground
calls, but only two pre-tick samples vetoed work across three candidate
runs. No idle slice handed off objects or wrote a checkpoint during the
offered wave. This test does not show a benefit when a durable reclaim
handoff competes with foreground I/O.

Three matched pairs used the same instrumented optimized binary on Linux
`7.0.0-44-generic`. Each arm started with a fresh preallocated 512 MiB
file-backed singleton, a 32 MiB file and its original snapshot, and a
64 MiB guard file. After seed export and remount, one client offered 96
1 MiB overwrites with `fsync` at 120 ms intervals. Another offered 192
aligned 4 KiB direct guard reads at 60 ms intervals, starting 30 ms later.
No receiver hold or test tick was armed. Both arms sampled the live
channel; only the veto arm acted on the sample. Both allowed the same
one-second idle tail after the last operation before clean export.

| Pair | Read p95 from offer, control → veto | Write and sync p95 from offer, control → veto | Through export, control → veto |
| --- | ---: | ---: | ---: |
| 1 | 10.74 → 9.74 ms | 41.95 → 41.14 ms | 14.598 → 14.611 s |
| 2 | 10.79 → 11.09 ms | 41.95 → 41.89 ms | 13.594 → 14.585 s |
| 3 | 10.18 → 18.83 ms | 40.30 → 51.60 ms | 13.617 → 13.616 s |
| Median | 10.74 → 11.09 ms | 41.95 → 41.89 ms | 13.617 → 14.585 s |

An offer was counted as missed when issue slipped by at least one of its
intervals; late operations were still run. Both arms missed two read
offers per run and one write offer in total. The control reported
120–131 idle slices during the wave; the veto arm reported 110–131.
After the wave, idle work handed off 10–25 entries per run. In both arms,
the measured frontend queue fell by 128 entries during close, from
1,430–1,445 to 1,302–1,317. Clean export did not mean all retirement
debt was cleared, and these counts do not measure physical reuse.
Every run reopened the exact 128 MiB of live and snapshot data read-only.

Neither the latency nor the time through export improved consistently.
The longer export in the second pair does not establish that the veto
caused it. A useful next test needs sustained overlap with actual handoff
or checkpoint work rather than more runs of this planning-heavy wave.
This is not a matched OpenZFS or Ceph comparison or a power-loss test.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Private source | `tidefs/tidefs@d5d5045df` |
| Optimized CLI | `9c2d8b0630ea3ee3b53ad2a6b081edbf03e1e7a5b5945907ea24caa1210c29f3` |
| Fixture | `3e4802d4693d1a0a314e26c633fa85ec25da3f3fa841e34108871ad335319efb` |
| Six-run log | `a6156f9b3e66361baa3898e20f85a24ca109057e51d5dfc28edff60502484573` |
| Per-offer and owner records | `f13e4532eb3a7f2222b91f38364b3d92e28e62837031226128e9554a9b82ef07` |

## Active dispatch on replacement roots

Use a disposable Linux guest with `/dev/fuse`. The command below makes
`/run` private before the test publishes its live-owner socket. It uses
real FUSE mounts over a development file image, not physical block media.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o size=8m tmpfs /run
  mkdir /run/tidefs
  cargo test --locked -p tidefs-posix-filesystem-adapter-daemon --lib \
    mounted_scheduler_defers_on_managed_root_replacement -- --ignored --nocapture
'
```

The fixture mounts the root, syncs a file, and then uses live-owner
unmount and mount requests to replace the carrier twice. It holds a fresh
kernel lookup inside the real callback while it offers one test tick to
the owner's scheduler. On Linux `6.8.0-147-generic`, the baseline ran the
tick during the read-only replacement's callback. The fixed build ran no
tick during each held callback and exactly one after release, on the
initial mount and both replacements. A tick also ran after each detach;
both replacements returned the synced file bytes.

The test does not enable the queued-channel veto or measure reclaim cost.
A tick admitted before dispatch can still complete.
