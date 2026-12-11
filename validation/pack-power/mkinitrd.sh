#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# CLI must retain its compile-time absolute path for the integration test.
set -eu
{ [ "$#" = 5 ] || [ "$#" = 6 ]; } || { echo 'usage: mkinitrd.sh ABSOLUTE_CLI SUITE STATIC_BUSYBOX UBLK_MODULE.ko[.zst]|builtin NEW_INITRD [BLOCK_MODULE.ko]' >&2; exit 2; }
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case "$1" in /*) ;; *) exit 2;; esac
out=$(realpath -m "$5"); test ! -e "$out";tmp=$(mktemp -d);trap 'rm -rf "$tmp"' EXIT
D=$tmp/root;mkdir -p "$D/bin" "$D/dev" "$D/proc" "$D/sys" "$D/tmp" "$D/run" "$D/member" "$D/tier"
install -D "$1" "$D$1";install "$2" "$D/suite";install "$3" "$D/bin/busybox";install "$here/init" "$D/init"
for name in sh mount insmod cat poweroff kill; do ln -s busybox "$D/bin/$name"; done
for exe in "$1" "$2";do
    ldd "$exe" >"$tmp/deps"; ! grep -q 'not found' "$tmp/deps" || exit 1
    for lib in $(awk '/=> \// {print $3} /^[[:space:]]*\// {print $1}' "$tmp/deps");do install -D "$lib" "$D$lib";done
done
case "$4" in builtin) :;; *.zst) zstd -dq -c "$4" >"$D/ublk_drv.ko";; *) cp "$4" "$D/ublk_drv.ko";; esac
if [ "$#" = 6 ]; then install "$6" "$D/block.ko"; fi
if [ -n "${TIDEFS_TEST_NVME_MODULE_RELEASE-}" ]; then
    mkdir "$D/nvme"
    modprobe --set-version "$TIDEFS_TEST_NVME_MODULE_RELEASE" --show-depends nvme >"$tmp/nvme"
    while read -r op module rest; do
        case "$op" in
            builtin) continue;;
            insmod) test -z "$rest";;
            *) exit 2;;
        esac
        name=${module##*/}
        case "$name" in
            *.ko.zst) name=${name%.zst}; zstd -dq -c "$module" >"$D/nvme/$name";;
            *.ko) install "$module" "$D/nvme/$name";;
            *) exit 2;;
        esac
        printf '%s\n' "$name"
    done <"$tmp/nvme" >"$D/nvme/modules"
fi
cc -O2 -Wall -Wextra -Werror -static "$here/gate.c" -o "$D/gate"
cc -O2 -Wall -Wextra -Werror -fPIC -shared "$here/cut-before-seal.c" -o "$D/cut-before-seal.so"
(cd "$D" && find . -print0 | cpio --null -o -H newc >"$tmp/init.cpio");gzip -1c "$tmp/init.cpio" >"$tmp/init.gz"; (set -C;cat "$tmp/init.gz" >"$out")
