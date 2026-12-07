#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
[ "$#" -ge 1 ] || { echo "usage: $0 ARM64_STATIC_BUSYBOX [MODULE.ko ...] > initrd.gz" >&2; exit 2; }
here=$(dirname "$0"); bb=$1; shift
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/bin" "$root/mod"
cp "$here/init" "$root/init"; cp "$bb" "$root/bin/busybox"
# Compile for the guest, not necessarily the machine building this archive.
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/open-missing.c" -o "$root/bin/open-missing"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-seek.c" -o "$root/bin/check-seek"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-sync.c" -o "$root/bin/check-sync"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-access.c" -o "$root/bin/check-access"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-readonly.c" -o "$root/bin/check-readonly"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-dirsync.c" -o "$root/bin/check-dirsync"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-listxattr.c" -o "$root/bin/check-listxattr"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-getxattr.c" -o "$root/bin/check-getxattr"
"${GUEST_CC:-aarch64-linux-gnu-gcc}" -std=c11 -Os -static "$here/check-statfs.c" -o "$root/bin/check-statfs"
: >"$root/load-virtio"
i=0
for mod do
    i=$((i + 1)); cp "$mod" "$root/mod/$i.ko"; printf '/bin/busybox insmod /mod/%d.ko\n' "$i" >>"$root/load-virtio"
done
python3 -B "$here/pack-initrd.py" "$root" "$i"
