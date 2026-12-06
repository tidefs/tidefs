#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Connect only to an existing vhost-user socket. No raw-drive fallback.
set -eu
if [ "$#" -ne 5 ] && [ "$#" -ne 6 ]; then
    echo "usage: $0 KERNEL INITRD SOCKET EXPECTED_SECTORS EXPECTED_SHA256 [EXPECTED_SERIAL]" >&2
    exit 2
fi
kernel=$1 initrd=$2 socket=$3 sectors=$4 digest=$5
[ -r "$kernel" ] && [ -r "$initrd" ] && [ -S "$socket" ] || exit 2
case "$socket" in *,*) echo 'comma in QEMU socket path' >&2; exit 2;; esac
case "$sectors" in ''|*[!0-9]*) exit 2;; esac
[ "$sectors" -gt 0 ] && [ "$sectors" -le 8192 ] || exit 2
case "$digest" in *[!0-9a-f]*) exit 2;; esac
[ "${#digest}" = 64 ] || exit 2
log=$(mktemp)
trap 'rm -f "$log"' EXIT
rc=0
timeout -k 5 90 qemu-system-aarch64 -nodefaults -no-user-config -no-reboot \
    -machine virt,accel=tcg,memory-backend=ram -cpu max -smp 1 -m 256M \
    -object memory-backend-memfd,id=ram,size=256M,share=on \
    -display none -monitor none -serial stdio -nic none \
    -kernel "$kernel" -initrd "$initrd" -append 'console=ttyAMA0 rdinit=/init panic=-1 loglevel=3' \
    -chardev "socket,id=tide,path=$socket" \
    -device vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on \
    >"$log" 2>&1 || rc=$?
cat "$log"
[ "$rc" = 0 ] || exit "$rc"
# A halted guest or a successful QEMU exit is not a successful disk read.
tr -d '\r' <"$log" | grep -Fx "guest-block sectors=$sectors block=4096 ro=1 sha256=$digest" >/dev/null
tr -d '\r' <"$log" | grep -Fx 'guest-block probe exit=0' >/dev/null
tr -d '\r' <"$log" | grep -Fx 'guest-block max-segment=4096 max-segments=32' >/dev/null
if [ "$#" -eq 6 ]; then
    case "$6" in ''|*[!0-9a-f]*) exit 2;; esac
    [ "${#6}" -eq 20 ] || exit 2
    tr -d '\r' <"$log" | grep -Fx "guest-block serial=$6" >/dev/null
fi
