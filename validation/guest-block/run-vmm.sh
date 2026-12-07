#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# One shared RAM region, one already-published private socket, no raw drive.
set -eu
[ "$#" = 4 ] || exit 2
kernel=$1 initrd=$2 socket=$3 extra=$4
[ -r "$kernel" ] && [ -r "$initrd" ] && [ -S "$socket" ] || exit 2
case "$socket" in *,*) exit 2;; esac
case "${TIDEFS_TEST_GUEST_ARCH:-aarch64}" in
    aarch64) machine=virt console=ttyAMA0 cpu=max qemu=qemu-system-aarch64;;
    x86_64) machine=q35 console=ttyS0 cpu=max qemu=qemu-system-x86_64;;
    *) exit 2;;
esac
exec "$qemu" -nodefaults -no-user-config -no-reboot \
    -machine "$machine,accel=tcg,memory-backend=ram" -cpu "$cpu" -smp 1 -m 256M \
    -object memory-backend-memfd,id=ram,size=256M,share=on \
    -display none -monitor none -serial stdio -nic none \
    -kernel "$kernel" -initrd "$initrd" -append "console=$console rdinit=/init panic=-1 loglevel=3 $extra" \
    -chardev "socket,id=tide,path=$socket" \
    -device vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on
