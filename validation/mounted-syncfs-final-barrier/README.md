# Mounted syncfs after a final member sync error

Run in an authorized x86-64 Linux test environment with KVM, a static BusyBox,
a C compiler with static libc and `cpio`, `gzip`, `mkfs.ext4`, GNU `nm`,
`objdump`, and `readelf`. Use an installed TideFS binary with ELF symbols and a
guest kernel with built-in FUSE, virtio-blk, and ext4. The positive kernel
must forward `FUSE_SYNCFS`; a successful syscall without an observed
opcode 50 is a failure. The default observer uses kernel FUSE tracepoints.
For the packaged kernel, use the test-only `/dev/fuse` header observer
instead. It matches request and successful reply writes by ID and records
no payload.

```sh
python3 validation/mounted-syncfs-final-barrier/run.py \
  "$CLI" "$KERNEL" "$BUSYBOX" "$NEW_ARTIFACTS"
```

To compare patched and stock images with the same installed CLI:

```sh
python3 validation/mounted-syncfs-final-barrier/run.py \
  "$CLI" "$PACKAGED_KERNEL" "$BUSYBOX" "$NEW_ARTIFACTS" \
  --device-observer --nonforwarding-kernel "$STOCK_KERNEL"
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

## Packaged kernel forwarding and final barrier

On December 13, 2026, the signed offline install from
`tidefs/tidefs@efd77fc38eb0b9c3ff41d00e21a0f487eb833221` supplied the CLI and
patched Linux `7.3.8`. The kernel backport landed unchanged in
`tidefs/tidefs@887aa49cd91dbe4df435fd93f4ed46a80e7bf57e`. The upstream
selftest passed all three cases on the patched image with no skips:
forwarding for a privileged opener that opts in, no forwarding without
opt-in, and no forwarding when the opener lacks `CAP_SYS_ADMIN` in the
initial user namespace even if the server sets the bit.

The local FUSE clean arm received and acknowledged opcode 50 before any
file or directory sync. The fault arm injected one `EIO` at the final
Pool member sync after root commit. Linux reported `EIO` for both that
request and subsequent directory sync, file sync, creation, and another
mount-wide sync. After each VM cut, a new read-only mount recovered the
original inode and all 393,235 bytes; the extra name was absent. That
recovery does not turn the failed syscall into an acknowledgment. The
stock image, using the same installed CLI, returned zero without sending
opcode 50. This test does not qualify physical power loss.

The installer verified all 28 closure paths and rejected six bad inputs
before import and two signed mismatches before publishing a profile. Its
separate M2 TCG test timed out before the write-phase cut markers; this
was not a complete offline transfer suite pass. The local FUSE test ran
from that verified receiver with its store bound read-only.

| Evidence | SHA-256 |
| --- | --- |
| Patched packaged kernel image | `9ed1256dc154bdec51d9f72f67e0a58ac463c1002cfe88697d7b4503f7cfafed` |
| Upstream kernel selftest, both images | `cd2523855b93f8369e91632d3382f9c6cc14fd7562c657165b4672f556e686fe` |
| Installed local carrier summary | `a1cfda8e8293abb9e566e99c5f8fba53776b766b7fede59f4c86420a9c1a63e2` |
| Failed barrier FUSE request and replies | `3baa3bfb140cfaa70f45645d40ff56c92d1271ae0be7adb8009a79bfb223b86a` |

## Signed local repeat on 333038d3e

The [signed, disconnected receiver](../offline-transfer/README.md#offline-verified-333038d3e)
again passed the local KVM control, clean, and final-sync fault arms on
`tidefs/tidefs@333038d3e`. The stock control returned zero without sending
opcode 50. The packaged Linux `7.3.8` kernel forwarded the clean request
before any file or directory sync. With one injected final member sync
failure, the request and all four follow-up operations returned `EIO`.
Fresh read-only boots after both cuts verified the same inode and exact
payload, and the extra name was absent. The failed sync did not
acknowledge the write; these are VM cuts, not physical power cuts.

| Artifact | SHA-256 |
| --- | --- |
| Local carrier summary | `c3e89493f21de3f1bbd740614a5555026f9ce67addad283f36a0199d2a96775b` |
| Fault-arm request and reply trace | `f2c396e96c686cf532394e750a3c4d8b6ebc123d1834c5487ab52a48f4379e54` |

## Signed final member sync on fab4ade97

On December 14, 2026, the signed offline receiver for
`tidefs/tidefs@fab4ade97db054b4dc4ee6a7220e72e8adb54069` passed the stock control,
clean `syncfs`, and final member sync error cases. The stock kernel returned
zero without forwarding opcode 50. The packaged Linux `7.3.8` kernel
forwarded the request before any file or directory sync. The clean request
succeeded. With one injected member error after the dirty commit, the
request and subsequent directory sync, file sync, creation, and repeat
`syncfs` each returned `EIO` on the same mount.

Fresh read-only mounts after both VM cuts recovered the original inode and
all 393,235 bytes, with no extra name. This recovery does not acknowledge the
failed sync, and neither cut qualifies physical power loss. The probe checked
the installed executable's call sites before arming on the final sync return
address. It recognizes the commit call even when the compiler inlines
`commit_if_dirty`; the carrier and member checks are unchanged.

| Artifact | SHA-256 |
| --- | --- |
| Installed CLI | `61e54e31fcf7c52a9c402c365bd71de499af6a2b0071cf32188543d52855ed8f` |
| Packaged kernel | `9ed1256dc154bdec51d9f72f67e0a58ac463c1002cfe88697d7b4503f7cfafed` |
| Run summary | `34ddbb5118da5aa3ebdf03a572d73100e48a27de105c89e08f6cf95e1462123b` |
| Fault-arm request and reply trace | `14337594a7f62299eaeeaa5aeb559ccc8055bd0df0501a368e5a2b7916ec7278` |
| Fault-arm cold read | `fe4c21d9f07435f7225a8aa1e295816d737de3794f3161262ce669f8ad185941` |
