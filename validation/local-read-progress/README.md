# Local FUSE read progress during a held write barrier

Run this test only as root in a disposable Linux FUSE guest. It needs a
normal dynamically linked `tidefsctl`, a C compiler, Python 3, `/dev/fuse`,
and an existing private scratch directory on an ordinary local filesystem.
The script creates and removes its own file member and mounts. Do not pass an
operator's mount as scratch.

```sh
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp same
python3 validation/local-read-progress/run.py /path/to/tidefsctl /var/tmp child
```

The fixture first commits exact content and exports normally. After a cold
reopen, it opens a reader and a writer on **different** files. A test-only
interposer holds the first `fsync` or `fdatasync` on this fixture's exact
member after arming. It pauses only the calling thread, not the owner
process. The reader uses an aligned `O_DIRECT` read so neither a warm kernel
page nor a blocked `open` or `close` can decide the outcome. The `child`
case starts the read on a different FUSE session attached to the same Pool.

The baseline prints `read blocked until release` in both cases. Add
`--require-overlap` to require exact bytes before release, with the writer
still waiting. Both modes also verify the new bytes after the real member
barrier returns. This test does not simulate power loss or claim support for
all direct I/O, degraded, or same-file concurrency cases.
