# Mounted close errors from a raw member write or barrier

Run as root on a disposable Linux QA guest with FUSE, a C compiler and a
fresh scratch parent. Use an installed, dynamically linked `tidefsctl`:

```sh
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch write
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch barrier
```

Each trial mounts the ordinary defaults on a fresh sparse raw file. The
preload targets only the backing member and the append containing the test
file's distinctive bytes. The buffered write must succeed and close must
return `EIO` in both cases:

- `write` (the default) refuses one `pwrite64`. The dirty bytes must still
  be readable, and the next independent file must close successfully.
  The client synchronizes both files and their directory and immediately
  kills the mount owner. A fresh mount checks all three names, sizes and
  contents on two passes.
- `barrier` lets the entire target append succeed, then refuses the next
  `fsync` or `fdatasync` of that member. The affected file read, file and
  directory sync, and independent create must refuse before reopen. The
  client kills the owner. A fresh mount checks the earlier acknowledged
  guard twice and confirms the refused create is absent. It does not
  require the unsynchronized target entry to survive or disappear.

The fixture checks exactly one injection per trial. It does not test short
member writes, grouped close or physical power loss. The scratch directory
keeps logs; a successful trial removes its member image.
