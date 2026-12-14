# Kernel RBD reference on four Linux guests

Run on an x86-64 Ubuntu QA host with KVM, the installed Ceph 19.2.3
packages (including monitor, manager, OSD and RBD tools), Python 3.12,
BusyBox, `mkfs.ext4`, `kmod` and a compiler with static libc. Use the same
kernel as the TideFS guest, with ext4 and virtio built in and matching RBD
and crypto modules on the host. The runner uses a private socket switch
and new raw-file disks; give it a nonexistent output directory with at
least 9 GiB available. Keep output private: the scratch disks contain
Ceph credentials.

```sh
consumer=validation/clustered-ublk-cut/consumer.c
kernel="/boot/vmlinuz-$(uname -r)"
python3 validation/ceph-rbd-reference/nested.py \
  "$kernel" /usr/bin/busybox "$consumer" "$scratch/rbd-reference"

python3 validation/clustered-ublk-cut/run.py \
  "$cli" "$kernel" /usr/bin/busybox "$ublk_module" "$scratch/tidefs" \
  --member-mib 2048 --rxe-root "$rxe_root" --blocks 3 \
  --warm-minority-read --reader-host-ram free --reader-cache-frames 2 --read-timing
```

If the matching modules are staged outside `/lib/modules`, pass
`--modules-root /absolute/module/root`. The runner still installs them at
the guest's normal `/lib/modules/RELEASE` path.

Each guest has two vCPUs and 1,152 MiB RAM. Three guests each run a monitor
and a BlueStore OSD; the fourth guest maps the RBD device. The test checks
three-member quorum, three clean replicas, a flushed seed, an exact
read-only reopen under a separate CephX credential, and 192 exact timed
4 KiB probes. The client uses secure Messenger v2. The `hot` and `miss`
labels identify the TideFS consumer's conditioning sequences; neither
sequence forces a cold read on Ceph. Use the same host and consumer source
for both carriers. Alternate carrier order across pairs; each carrier needs
a fresh output directory for every trial. Each timing line reports sample
count, p50 and p95 in milliseconds, guest CPU steal percentage, timed reads
per second and reads per second including the conditioning work. Equal raw
disk sizes do not make BlueStore and TideFS persistence layouts equivalent.
This compares the delivered read paths, not physical media or durability.

## Time a warm 128 KiB read

Use the range-witness build and the same consumer source for both carriers.
Append `--wide` to the RBD command and use these options for TideFS:

```text
--member-mib 2048 --rxe-root <rxe-root> --blocks 2 --warm-minority-read
--read-window-order wide-first --read-window-queue range --read-window-timing
```

Run three pairs in order: RBD/TideFS, TideFS/RBD, RBD/TideFS. Both arms
seed blocks 2049 and 2050 before the read-only export. The consumer issues
one aligned direct read per sample from block 2048 and checks all 128 KiB,
including 30 holes. After priming, each run records three batches of 64
samples. Check that the TideFS arm fetched no peer payload while timing
and that each RBD batch saw network traffic through the private switch.

Each `WIDE-SAMPLES` line contains the carrier, batch number, wall time
in ns, and 64 individual syscall durations in ns. For each batch, take the
61st sorted duration as nearest-rank p95. Divide 8 MiB by the wall time to
include application verification in throughput. Use the median of three
batches per run, then the median across the three runs for each carrier.
Compare the spread across runs with the acceptance allowance; do not treat
any difference in protection or network transport as matched durability.
