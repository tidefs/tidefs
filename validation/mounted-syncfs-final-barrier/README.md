# Mounted syncfs after a final member sync error

Run in an authorized x86-64 Linux test environment with KVM, a static BusyBox,
a C compiler with static libc and `cpio`, `gzip`, `mkfs.ext4`, GNU `nm`,
`objdump`, and `readelf`. Use an installed TideFS binary with ELF symbols and a
guest kernel with built-in FUSE, virtio-blk, ext4 and FUSE tracepoints.
The kernel must forward `FUSE_SYNCFS` (for example `7.4.0-070400rc6-generic`);
a successful syscall without an observed opcode 50 is a failure, not a pass.

```sh
python3 validation/mounted-syncfs-final-barrier/run.py \
  "$CLI" "$KERNEL" "$BUSYBOX" "$NEW_ARTIFACTS"
```

The runner creates its own raw mirror members and never opens host disks as
members. The fault arm injects exactly one `EIO` into the post-commit Pool
barrier at the selected member. It joins the Linux `syncfs` request to its
`EIO` reply and verifies that the same mount refuses directory and file
`fsync`, file creation, and another `syncfs`. No scoped sync precedes the
first mount-wide sync. A separate clean mount must acknowledge the operation.
In both arms the runner cuts the VM with the writer still open, then verifies
exact bytes, inode identity and the absence of the extra name via a fresh
read-only mirror. The test does not qualify physical power loss or a kernel
that does not forward the request.
