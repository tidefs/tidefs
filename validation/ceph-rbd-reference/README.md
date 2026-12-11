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
git show 67a1bc158:validation/clustered-ublk-cut/consumer.c > "$scratch/consumer.c"
python3 validation/ceph-rbd-reference/nested.py \
  "/boot/vmlinuz-$(uname -r)" /usr/bin/busybox \
  "$scratch/consumer.c" "$scratch/rbd-reference"
```

Each guest has two vCPUs and 1,152 MiB RAM. Three guests each run a monitor
and a BlueStore OSD; the fourth guest maps the RBD device. The test checks
three-member quorum, three clean replicas, a flushed seed, an exact
read-only reopen under a separate CephX credential, and 192 exact timed
4 KiB probes. The client uses secure Messenger v2. The `hot` and `miss`
labels identify the TideFS consumer's conditioning sequences; neither
sequence forces a cold read on Ceph. Count these results as a reference
run, not a head-to-head comparison or a physical-node durability test.
