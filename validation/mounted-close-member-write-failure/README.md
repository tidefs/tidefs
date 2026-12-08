# Mounted close error from a raw member write

Run as root on a disposable Linux QA guest with FUSE, a C compiler and a
fresh scratch parent. Use an installed, dynamically linked `tidefsctl`:

```sh
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch
```

The fixture mounts the ordinary defaults on a fresh sparse raw file. Its
preload refuses one `pwrite64` containing the target file's distinctive bytes
on that member only. A successful buffered write must not mask this failed
placement: its close returns `EIO`, and the dirty bytes are still readable.
The next independent file must close successfully. After explicit file and
directory synchronization, the fixture immediately kills the mount owner,
reopens the same member without the preload and checks every name, size and
byte on two passes.

This tests one rejected raw write, not a short write, failed durability
barrier, grouped close, or physical power cut. The scratch directory keeps
logs; the successful trial removes its member image.
