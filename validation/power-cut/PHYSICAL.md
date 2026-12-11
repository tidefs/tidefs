# M2 power-loss test on physical media

Use this procedure on a dedicated, approved bench. The test writes two
file-backed canonical members on a scratch ext4 filesystem. It covers
that configured persistence stack only, not a raw TideFS member or a
clustered pool. The existing VM runner is a rehearsal; a QEMU kill is
not a power-loss result.

## Prepare the bench

- Use a sacrificial local NVMe device, an independent console recorder,
  and an independent power controller that can remove power from both the
  test machine and the device. Confirm that auxiliary power won't keep the
  device alive. Record the test machine, device serial and firmware,
  controller and cache configuration, and how the controller witnesses
  power removal. Disconnect unrelated writable media.
- Prepare a blank ext4 filesystem of at least 64 MiB **on the approved
  scratch device**. Record its nonzero UUID and Linux block device path.
  The initramfs never formats devices. The UUID check prevents accidental
  use of a different filesystem; it does not identify a cloned device or
  replace physical custody of the scratch media.
- Start from the exact installed release candidate. Record its Git
  revision, locked inputs, package evidence, and exact kernel configuration.
  Use the release kernel if it has the necessary device and console drivers
  built in. Record and qualify any different target configuration instead of
  presenting a VM kernel result as a test of that configuration.

From the corresponding source, stage the boot fixture into a new directory:

```sh
python3 validation/power-cut/run.py "$CLI" "$KERNEL" "$BUSYBOX" "$UBLK_KO" \
    "$ARTIFACTS" --external-boot stage
```

Use the installed `tidefsctl`, static BusyBox, and the matching uncompressed
ublk module or `builtin`. The staging step records the hashes in
`boot.sha256`; it doesn't touch the scratch device. The pinned QEMU kernel
has built-in NVMe, ext4 and 8250 console support. The bench boot method and
console must be independently suitable for the target. For example, with
8250 serial, select these kernel arguments (replace the device and UUID):

```text
console=ttyS0,115200 rdinit=/init loglevel=4 panic=-1 tidefs_m2_device=/dev/nvme0n1 tidefs_m2_uuid=<uuid> tidefs_m2=<phase>
```

Use the same kernel and initramfs for all phases. Do not mix media from
an older fixture with this initramfs: the volume payload includes a marker
that identifies the frame to damage. Do not edit the media between phases. Image it without journal replay or any writable mount;
retain the images separately from the medium used for continuation.

## Run the four boots

| Phase | Observe on the external console | Bench action |
| --- | --- | --- |
| `write` | `M2:rename-acked` and `M2:flush-acked` | Remove power after both acknowledgements, with no guest/OS shutdown, unmount or detach. Record their order and the actual cut. Retain the post-cut image. |
| `torn` | `M2:torn-files` and `M2:torn-volume`, each with offset and generation | The fixture persists 88 bytes of the takeover descriptor for each member and stalls before returning to the recovery code. Remove power again and retain the second post-cut image. This is a controlled partial write followed by physical loss, not a claim about natural sector tears. |
| `verify` | `M2:rename-recovered`, `M2:volume-recovered`, `M2:verified`, `M2:exit=0` | Verify exact replacement, absence of the staging name, both volume blocks and a hole. Keep the final console log. |
| `corrupt` | `M2:corrupted-byte`, `M2:corrupt-read-eio`, `M2:corruption-denied`, `M2:volume-corrupted-byte`, `M2:volume-corrupt-read-eio`, `M2:volume-corruption-denied`, `M2:exit=0` | Damage only fresh copies of the recovered members. Keep the live `EIO` and fresh admission refusal for both FUSE and ublk. |

Require one `M2:scratch-selected` for the expected device and UUID on each
boot. If a cut is not witnessed, a required marker is absent, or either of
the cut phases exits before power removal, the run is not evidence for
that boundary. Keep the console and controller logs with the boot and
post-cut media hashes. Boot `verify` on the original twice-cut media; a
copy is for retention, not a replacement for the cold-device observation.

To rehearse the same boot path without hardware, add `--external-boot
rehearse` in place of `--external-boot stage`. The runner creates a private
emulated NVMe device, checks that the wrong UUID and a missing device
leave the image byte-identical, and runs all four phases. Label its cuts
as VM interruptions when recording the result.
