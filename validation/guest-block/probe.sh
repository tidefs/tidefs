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
if [ "$#" -eq 6 ]; then
    case "$6" in ''|*[!0-9a-f]*) exit 2;; esac
    [ "${#6}" -eq 20 ] || exit 2
fi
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
# Compare every probe marker in order. With no expected serial, omit only
# that field; capacity, limits and digest are still checked on both reads.
fields="sectors=$sectors block=4096 ro=1 size_max=4096 seg_max=32 sha256=$digest"
if [ "$#" -eq 6 ]; then fields="$fields serial=$6"; fi
expected="guest-block before $fields
guest-block unbound
guest-block after $fields
guest-block probe exit=0"
markers() {
    while IFS= read -r line; do
        case "$line" in
            'guest-block before '*|'guest-block after '*)
                if [ "$1" = optional ]; then line=${line% serial=*}; fi
                ;;
            'guest-block '*) ;;
            *) continue ;;
        esac
        printf '%s\n' "$line"
    done
}
serial_check=optional
[ "$#" -eq 5 ] || serial_check=required
actual=$(tr -d '\r' <"$log" | markers "$serial_check")
[ "$actual" = "$expected" ] || { echo 'guest-block: unexpected rebind trace' >&2; exit 1; }
