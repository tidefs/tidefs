# Mounted close errors from a raw member write or barrier

Run as root on a disposable Linux QA guest with FUSE, a C compiler and a
fresh scratch parent. Use an installed, dynamically linked `tidefsctl`:

```sh
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch write
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch barrier
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch complete-cut
bash validation/mounted-close-member-write-failure/run.sh /path/to/tidefsctl /path/to/scratch torn-cut
```

Each trial mounts the ordinary defaults on a fresh sparse raw file. The
preload targets only the backing member and the append containing the test
file's distinctive bytes. The buffered write must succeed in all cases:

- `write` (the default) refuses one `pwrite64`. Close returns `EIO`. The dirty bytes must still
  be readable, and the next independent file must close successfully.
  The client synchronizes both files and their directory and immediately
  kills the mount owner. A fresh mount checks all three names, sizes and
  contents on two passes.
- `barrier` lets the entire target append succeed, then refuses the next
  `fsync` or `fdatasync` of that member. Close returns `EIO`. The affected file read, file and
  directory sync, and independent create must refuse before reopen. The
  client kills the owner. A fresh mount checks the earlier acknowledged
  guard twice and confirms the refused create is absent. It does not
  require the unsynchronized target entry to survive or disappear.

- `complete-cut` and `torn-cut` first sync an empty target and its parent
  directory. The interposer persists either the entire append including
  its tail, or exactly its first 4,096 bytes. It then kills the owner
  before the write returns to TideFS. The client must not see a successful
  close. A read-only reopen checks the empty file and its guard twice.
  A fresh writable owner replaces the file, syncs file and directory,
  and dies without export. A final read-only mount checks the exact new
  data and unchanged guard twice.

The fixture checks exactly one injection per trial. The cut cases force
specific byte images and lose the owner; they do not model physical
power loss or establish recovery at every split point. The scratch
directory keeps logs; a successful trial removes its member image.

Two repetitions of all four cases passed on Linux `7.0.0-44-generic`
with ext4 on the guest's dedicated SSD-backed disk. The complete write
was 5,762 bytes. Both cut modes returned `ECONNABORTED` to the caller.

| Item | Pin |
| --- | --- |
| Stock TideFS revision | `tidefs/tidefs@1fdea4732` |
| Stock CLI SHA-256 | `f79d9b8cfa93e6e482c26264e0f32a036006777c006165559952dbceb074a1e5` |
| Mounted SSD log SHA-256 | `6565d8775c88c42091aa91f2a2e615893102ced9159eb6c9d416fa7228099b5b` |
