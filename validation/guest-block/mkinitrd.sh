#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Write to stdout; the optional uncompressed modules are in dependency order.
set -eu
[ "$#" -ge 1 ] || { echo "usage: $0 STATIC_BUSYBOX [MODULE.ko ...] > initrd.gz" >&2; exit 2; }
here=$(dirname "$0"); bb=$1; shift
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/bin" "$root/sys" "$root/dev" "$root/mod"
cp "$here/init" "$root/init"; cp "$bb" "$root/bin/busybox"
if [ -n "${TIDEFS_TEST_GUEST_RECLAIM:-}" ]; then
    cp "$TIDEFS_TEST_GUEST_RECLAIM" "$root/bin/reclaim"
    chmod +x "$root/bin/reclaim"
fi
if [ -n "${TIDEFS_TEST_GUEST_RESET:-}" ]; then
    cp "$TIDEFS_TEST_GUEST_RESET" "$root/bin/reset-probe"
    chmod +x "$root/bin/reset-probe"
fi
chmod +x "$root/init" "$root/bin/busybox"
for cmd in sh mount sleep basename readlink sha256sum cat insmod; do ln -s busybox "$root/bin/$cmd"; done
printf 'set -e\n' >"$root/load-virtio"
i=0
for mod do
    i=$((i + 1)); cp "$mod" "$root/mod/$i.ko"; printf 'insmod /mod/%d.ko\n' "$i" >>"$root/load-virtio"
done
# Keep the intermediate archive outside the input tree; propagate cpio errors.
(cd "$root" && find ./init ./load-virtio ./dev ./sys ./bin ./mod -print >entries && cpio -o -H newc <entries >archive.cpio)
gzip -c "$root/archive.cpio"
