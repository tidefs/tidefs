# Reopen a retained file on Linux FUSE

Run as root in a disposable Linux VM with FUSE, `fusermount3`, `findmnt`,
`losetup` and `udevadm`. Use a private mount namespace with its own
`/run/tidefs`, and provide writable scratch for a disposable 128 MiB loop
member.

```sh
python3 -I validation/fuse-open-retained/run.py /path/to/tidefsctl /path/to/scratch strict
python3 -I validation/fuse-open-retained/run.py /path/to/tidefsctl /path/to/scratch writeback
```

The fixture keeps a file descriptor open while removing the file's last
name, once with unlink followed by create and once with rename over the
old name. A fresh open through `/proc/self/fd` must find the retained inode
and its original bytes. A second open with `O_TRUNC`, write and `fdatasync`
must change only that inode, not the file now occupying the name.

The fixture kills the FUSE owner before closing the retained descriptors.
A fresh read-only import must return the exact surviving names, inodes and
bytes, refuse a writable truncate, and export cleanly. The success marker
is `FUSE-RETAINED-OPEN-RECOVERY-PASS`. This is not a power-loss test or a
near-full allocation test.
