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
- From a trusted inventory boot, identify the approved whole namespace
  (for example, `/dev/nvme0n1`). Record its nonzero namespace WWID from
  `/sys/block/nvme0n1/wwid` and correlate it with the recorded device
  serial before continuing. Prefer `uuid.` or `eui.`. If Linux reports
  the `nvme.` vendor/serial/model/namespace-ID tuple, use it only after
  verifying the controller's serial is unique and the namespace ID is
  pinned. If identity is missing, zero, or duplicated, stop and select
  another scratch namespace. Do not hotplug or reconfigure the device
  during the trial.
- Prepare a blank ext4 filesystem of at least 64 MiB **on that approved
  scratch namespace**. Record its nonzero filesystem UUID separately
  from the namespace WWID. The initramfs does not format devices. It
  checks both identities before mounting, including before ext4 journal
  replay. The WWID detects an ordinary clone on a different namespace;
  it cannot authenticate hardware or replace physical custody.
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
ublk module or `builtin`. Staging writes `bzImage`, `boot.cpio.gz` and
`boot.sha256` without touching the scratch device. Keep the manifest and
its digest with the package provenance. Copy all three files to the bench,
check the manifest against the recorded digest, then verify both local files:

```sh
(cd "$BENCH_BOOT_DIR" && sha256sum --strict -c boot.sha256)
```

Boot those verified files. A manifest copied with the images checks their
bytes against the recorded digest, not the publisher's identity. The pinned
QEMU kernel has built-in NVMe, ext4 and 8250 console support. The bench boot
method and console must be independently suitable for the target. For example,
with 8250 serial, select these kernel arguments (use the recorded values):

```text
console=ttyS0,115200 rdinit=/init loglevel=4 panic=-1 tidefs_m2_device=/dev/nvme0n1 tidefs_m2_uuid=<ext4-uuid> tidefs_m2_nvme_wwid=<namespace-wwid> tidefs_m2=<phase>
```

Restage older boot fixtures before using these arguments. If the device
path changes between boots, reidentify the same medium against the recorded
WWID, filesystem UUID and serial before updating the path.

Use the same kernel and initramfs for all phases. Do not mix media from
an older fixture with this initramfs: the volume payload includes a marker
that identifies the frame to damage. Do not edit the media between phases. Image it without journal replay or any writable mount;
retain the images separately from the medium used for continuation.

## Check the bench before the first write

Boot the verified pair with `tidefs_m2=preflight`. Use the same device,
UUID and WWID arguments as the four test phases. Require the exact
`M2:scratch-selected` line, `M2:preflight-unmounted` and `M2:exit=0` on
the independent console. This checks the device identity, ext4 and FUSE
driver registration, `/dev/fuse`, and `/dev/ublk-control`. It reads the
scratch superblock without mounting it or replaying its journal. It does
not exercise either data carrier, verify the media's cache configuration,
or approve a power cut. Stop on any refusal or missing marker.

## Run the four test phases

| Phase | Observe on the external console | Bench action |
| --- | --- | --- |
| `write` | `M2:rename-acked` and `M2:flush-acked` | Remove power after both acknowledgements, with no guest/OS shutdown, unmount or detach. Record their order and the actual cut. Retain the post-cut image. |
| `torn` | `M2:torn-files` and `M2:torn-volume`, each with offset and generation | The fixture persists 88 bytes of the takeover descriptor for each member and stalls before returning to the recovery code. Remove power again and retain the second post-cut image. This is a controlled partial write followed by physical loss, not a claim about natural sector tears. |
| `verify` | `M2:rename-recovered`, `M2:volume-recovered`, `M2:verified`, `M2:exit=0` | Verify exact replacement, absence of the staging name, both volume blocks and a hole. Keep the final console log. |
| `corrupt` | `M2:corrupted-byte`, `M2:corrupt-read-eio`, `M2:fuse-corrupt-refused --read-only`, `M2:fuse-corrupt-refused --canonical-edit`, `M2:corruption-denied`, `M2:volume-corrupted-byte`, `M2:volume-corrupt-read-eio`, `M2:volume-corruption-denied`, `M2:exit=0` | Damage only fresh copies. Keep the live `EIO`, both fresh FUSE refusals and the fresh ublk writer refusal. The refusal markers check that the corresponding original and damaged copy stay unchanged. |

Require one `M2:scratch-selected` with the expected device, filesystem
UUID and namespace WWID on each boot. If a cut is not witnessed, a required marker is absent, or either of
the cut phases exits before power removal, the run is not evidence for
that boundary. Keep the console and controller logs with the boot and
post-cut media hashes. Boot `verify` on the original twice-cut media; a
copy is for retention, not a replacement for the cold-device observation.

To rehearse the same boot path without hardware, add `--external-boot
rehearse` in place of `--external-boot stage`. This writes the same three
boot files and boots the exact kernel and initramfs it records. If advancing
a rehearsed pair to the bench, transfer those files, not a separately staged
initramfs. The runner creates a private emulated NVMe namespace and a
byte-identical clone under the same device
name with a different controller serial in its namespace WWID. Wrong
filesystem UUID, missing
device, missing or zero WWID, and the clone must all refuse and leave
both images byte-identical to their preflight bytes. The approved namespace
then runs all four phases. The `preflight` boots on fresh and twice-cut
media must leave the entire scratch image byte-identical. Boot `verify`
on the original twice-cut media after this no-mount check. Label the
cuts as VM interruptions.

### Namespace-guard rehearsal

With the QA-signed `aaf6e1b43` runtime and the updated external fixture,
all five refusal boots left the tested images unchanged. The clone was
refused for a WWID mismatch, not for its (matching) ext4 UUID. The four
intended-namespace boots passed both VM cuts, cold recovery and both
corruption checks. The ordinary virtio-blk owner-loss test also passed
with the same runtime and updated fixture. No physical device was tested.

| Guest artifact | SHA-256 |
| --- | --- |
| Namespace rehearsal and ordinary owner loss | `31bb6d2203d9201dd580db3d66a0ea2c68582e71155d93250cfe69107ba2c4e1` |
| Staged bench fixture manifest | `7b9fa17c976431d39990f99fab14b993cc4335afe4d093df680058050009dd17` |
| Verified initramfs | `455589b7a394e6439581bbe51683c9c83fcaedcc26d2adf758c7eb691eec11db` |

### Guarded rehearsal on the stock `837133f1f` QA install

The exact offline `837133f1f9399619a0ba1ac12d70bfb579d8d2a4` install
supplied the CLI and stock Linux 7.3.8 kernel. The stored kernel config
has built-in NVMe, ext4, FUSE, ublk, initramfs and serial console support.
The booted kernel matched the installed kernel and the initramfs CLI
matched the installed CLI byte for byte. No fixture files differed
from that archived revision.

Five refused boots left the images unchanged. The clone had the same
ext4 UUID but a different emulated namespace WWID. Two successful
preflights, one fresh and one after the second cut, left the entire
scratch image unchanged without mounting it. After both VM cuts, cold
verify recovered the acknowledged name, file data and volume data.
The corruption boot reported explicit `EIO` and refused fresh read-only
and writable FUSE mounts and a fresh writable ublk attachment.

All 11 expected consoles and both cut images are retained. The wrapper
exited nonzero after the boots because the fixture's `sha256.txt` uses
one space rather than the checksum tool's separator. A separate verifier
checked the exact expected path and digest of all 12 entries; the original
list, log, and nonzero result remain in the evidence. Both entries of the
portable `boot.sha256` checked without any conversion.

| Exact guest artifact | SHA-256 |
| --- | --- |
| Stock rehearsal check-list | `a5d3c8bb0d34c3329bcf944ffae93e16f9deea069416b82056f39d2fcf1fefa6` |
| Portable manifest of the booted pair | `244727f3f4e6e4a06ecdbdd83f7fda084bdc317697941e3cecf9ca4fba284271` |
| Booted initramfs | `b1ac9df3a0897ba0bf15a6659e5f2b13ec44e8e47723d92ea3b622e02ea6036a` |

This used emulated NVMe and VM interruption. It did not use an approved
physical namespace, independent power controller, or external console.
It does not clear M2 or qualify another package.
