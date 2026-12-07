# Mounted inode-cache lookup

Run in disposable Linux with `/dev/fuse`, mount privileges, `findmnt`,
`fusermount3`, and Python 3. Use a private scratch directory on the same host
for both CLI builds. Give the client and the FUSE owner different CPUs to
avoid scheduler changes obscuring the comparison. Replace `4` and `5` with CPUs
available to the test process:

```sh
taskset -c 4 python3 validation/inode-arc/run.py "$scratch" "$baseline" "$candidate" \
    --owner-cpu 5 --rounds 6 --passes 24
```

The runner creates a file-backed Pool and retains the fixture and logs in
scratch. Both binaries mount the same exported fixture with strict coherency
(zero attribute TTL). It opens each file and checks inode numbers before
timing repeated `fstat` on those handles. Each sample is the mean per `fstat`
for one pass. Compare the median of run medians separately for 32 and 960
inodes, and inspect the individual samples. This isolates warm metadata and is
not a data throughput or OpenZFS comparison.

The last CLI must also report a changed mode through an existing open handle,
preserve inode identity through rename, and read the payload through the
surviving hard link after removal and clean export/reopen.
