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


## Stock packaged kernel control

On December 13, 2026, the unmodified packaged Linux `7.3.8` returned zero
from `syncfs` on an ordinary TideFS FUSE mount without sending opcode 50.
In two new KVM guests, the same built CLI from `tidefs/tidefs@efd77fc38eb0b9c3ff41d00e21a0f487eb833221`
received and acknowledged a create request, but neither guest saw the
mount-wide request. The forwarding oracle rejected the stock kernel when
it was substituted for the positive arm. No file or directory sync
preceded the syscall. This control does not measure what survived a cut.

The [upstream three-case selftest](https://github.com/torvalds/linux/commit/e64a46aefc012facbe6114a460e6faeeb4d28b12)
independently failed the privileged opt-in case on the same stock image.
Its no-opt-in and unprivileged-opener cases passed, with no skips. This
stock test does not qualify the [Linux backport](https://github.com/torvalds/linux/commit/989db66818a40b48da6ff06329ff2f5d0c866f93).

| Evidence | SHA-256 |
| --- | --- |
| Unmodified packaged kernel image | `5843baea027dd51e94cf0c0bdafb1eb7dcc0d1d31ea6c48898dff48ab54b3bcc` |
| CLI | `5e3565f19affcdd06c2cfc5166713d1d8355e3b83eea84d89c1b6dd2ad69db15` |
| Stock FUSE control guest | `650a0b1fcd76729a2d16248d7b361fd0d95de1d92ec402c52460a46972e51401` |
| Stock kernel substituted for positive arm | `331372cb0f2474aea0c45433d3f21352453519688029ddc42e9fc44e1bb79648` |
| Upstream selftest on stock kernel | `b1e16a0e4ec7d9ff42130bf328b0ae034425007641ee01517791bb68db6e66c6` |
