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
