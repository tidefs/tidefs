#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
umask 077
if [[ $# != 5 || ! $4 =~ ^([2-9]|[1-5][0-9]|6[0-4])$ ]]; then
    echo "Usage: $0 KERNEL ZFS_INITRAMFS_ROOT CONSUMER BLOCKS NEW_OUTPUT_DIRECTORY" >&2
    exit 2
fi
kernel=$(realpath -e -- "$1")
root=$(realpath -e -- "$2")
consumer=$(realpath -e -- "$3")
out=$(realpath -m -- "$5")
[[ -f $kernel && -d $root && -x $root/bin/busybox && -x $root/bin/modprobe &&
   -x $root/sbin/zpool && -x $root/sbin/zfs && -x $consumer && $out != *,* ]]
[[ $(findmnt -rn -o FSTYPE -T "$(dirname -- "$out")") == ext4 ]]
[[ $(df -B1 --output=avail "$(dirname -- "$out")" | tail -1) -gt $((2 << 30)) ]]
mkdir -- "$out"
cd -- "$out"
cp -a -- "$root" initramfs
for dir in bin dev etc lib proc run state sys; do mkdir -p "initramfs/$dir"; done
install -m 755 -- "$consumer" initramfs/bin/consumer
printf '%s\n' "$4" > initramfs/count
cat > initramfs/init <<'INIT'
#!/bin/sh
set -eu
export PATH=/bin:/sbin
export LD_LIBRARY_PATH=/usr/lib/x86_64-linux-gnu:/lib/x86_64-linux-gnu
trap 'rc=$?; echo "ZVOL-EXIT $rc"; busybox poweroff -f' EXIT
busybox mount -t proc proc /proc
busybox mount -t sysfs sys /sys
busybox mount -t devtmpfs dev /dev
busybox mount -t tmpfs -o mode=0755 tmpfs /run
busybox mount -t ext4 /dev/vda /state
/bin/modprobe zfs
zfs version
mode=
for word in $(busybox cat /proc/cmdline); do case "$word" in zvol=*) mode=${word#*=};; esac; done
count=$(busybox cat /count)
case "$mode" in
    seed)
        # Partitions are already present at boot, so no udev relabel is needed.
        zpool create -d -o cachefile=none -o ashift=12 -O mountpoint=none \
            -O compression=off -O checksum=on bench mirror /dev/vdb1 /dev/vdc1 /dev/vdd1
        zfs create -b 4096 -o sync=standard -V 67108864 bench/read;;
    read)
        zpool import -N -d /dev/vdb1 -d /dev/vdc1 -d /dev/vdd1 -o readonly=on -o cachefile=none bench;;
    *) exit 2;;
esac
for i in 1 2 3 4 5; do [ ! -b /dev/zd0 ] || break; busybox sleep 1; done
[ -b /dev/zd0 ]
zpool status -P bench
zfs get -Hp -o property,value volsize,volblocksize,readonly,compression,checksum,sync,primarycache bench/read
case "$mode" in
    seed) consumer measure-seed /dev/zd0 "$count"; zfs set readonly=on bench/read;;
    read) consumer measure-read /dev/zd0 "$count";;
esac
zpool export bench
busybox sync
busybox umount /state
echo "ZVOL-DONE $mode"
INIT
chmod 755 initramfs/init
(cd initramfs; find . -print0 | cpio --quiet --null -o -Hnewc --owner=0:0 | gzip -1) > boot.gz
sha256sum "$kernel" "$consumer" boot.gz > inputs.sha256
truncate -s 384M state.raw
mkfs.ext4 -q -F state.raw
members=()
for n in 1 2 3; do
    truncate -s 192M "member$n.raw"
    printf 'label: gpt\nstart=2048\n' | sfdisk --quiet "member$n.raw"
    members+=(-drive "if=none,id=d$n,file=member$n.raw,format=raw,cache=none"
              -device "virtio-blk-pci,drive=d$n,serial=cut-$n")
done
for mode in seed read; do
    timeout 135 qemu-system-x86_64 -machine q35,accel=kvm -cpu host -smp 2 -m 1152 \
        -no-user-config -nodefaults -display none -monitor none -serial stdio -no-reboot \
        -kernel "$kernel" -initrd boot.gz -append "console=ttyS0 rdinit=/init loglevel=4 panic=-1 zvol=$mode" \
        -drive if=none,id=d0,file=state.raw,format=raw,cache=none -device virtio-blk-pci,drive=d0,serial=cut-0 \
        "${members[@]}" -nic none > "$mode.serial" 2>&1
    tr -d '\r' < "$mode.serial" > "$mode.log"
    grep -Fxq "ZVOL-DONE $mode" "$mode.log"
    grep -Fxq 'ZVOL-EXIT 0' "$mode.log"
done
for sample in "cold $4" 'warm 64'; do
    pattern="CUT-READ-TIME $sample [1-9][0-9]* [1-9][0-9]*"
    [[ $(grep -Exc "$pattern" read.log) = 1 ]]
    grep -Ex "$pattern" read.log
done
