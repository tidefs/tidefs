# Mixed `syncfs` comparison on disposable virtio media

Use this fixture only inside a dedicated Linux QA host with KVM. The
runner boots a guest with networking disabled and one disposable raw
image. It does not import, mount or format a device on the outer host.
Use a new artifacts directory. Each `*.member` is created exclusively
inside that directory. A failed trial preserves its image and serial log
until the enclosing QA allocation is cleaned up.

Supply the three arena binaries from the same revision and the matching
Linux 7.3.8 kernel, OpenZFS 2.4.5 module closure and userland. The runner
also needs a static BusyBox, Python 3, a static C toolchain, QEMU, `cpio`,
`gzip`, `readelf`, `modinfo`, any needed module decompressor, and
`/usr/sbin/mkfs.ext4`. Run the one-turn check before the three-round
comparison:

```sh
sudo python3 run.py BINARIES bzImage BUSYBOX ZFS_USER ZFS_MODULES NEW_SCRATCH --mode smoke
sudo python3 run.py BINARIES bzImage BUSYBOX ZFS_USER ZFS_MODULES ANOTHER_NEW_SCRATCH --mode matrix
```

Each turn calls `mkdirat`, issues two ordinary 128 KiB overwrites at
aligned offset zero on held descriptors, and calls `syncfs`. File
creation, seed snapshot, import and cold checks are outside the timed
window. Settled throughput includes the final OpenZFS `zpool sync`
and export, or the arena's FUSE teardown and backing unmount. The
buffered smoke additionally checks the media selector after `syncfs`
and before teardown. Its timings are not part of the matrix.

OpenZFS uses the raw virtual partition. The arena needs a regular file,
which is preallocated on ext4 over an identical virtual partition. Both
use fresh, preallocated virtual disk images with `cache=none` and the
same guest configuration. This preserves application and device
settings but not identical filesystem layering. A fresh guest verifies
exact files, all created names, and the retained seed data in each arm.
OpenZFS also performs a scrub. The arena arm verifies its retained seed
bytes, not a production scrub. The experiment is not a power-cut test.

### Buffered phase attribution

On this experiment branch, use `run.py ... --mode smoke --arena-phases`
for the one-turn check, or `--mode matrix --arena-phases` for four pairs
of 64 turns with tracing off/on in alternating order. Both arms use the
same instrumented binaries and file-backed member. Neither changes
publication order. A fresh guest verifies the resulting names, both
live bodies, and retained seed bytes after each timed run. The smoke
also checks the selected generation before clean export can change it.

The guest timestamps WRITE dispatch, actual host WRITE execution,
publisher work and the `SYNCFS` reply against `CLOCK_MONOTONIC`.
It saves the trace in initramfs files and prints it to the serial log
after settling. `phases.py LOG ...` checks the whole phase order against
application times. It applies only to this serial workload; it does not
correlate overlapping requests. Run it on `*-phase-on.run` logs only.

`phase-results.jsonl` holds the paired application results.
`phase-durations.json` attributes 256 traced turns. Tracing increased
settled time in every pair despite the same bytes and similar flush
counts. Use the trace to locate waits, not as the performance baseline.
Intervals include descheduling. They do not measure physical persistence
or show how much of a flush elapsed in ext4 versus lower layers.
