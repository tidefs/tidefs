#!/bin/bash
set -euo pipefail
# Run only on a disposable Linux host with KVM and a matching ublk module.
if [[ $# != 3 || $(id -u) != 0 ]]; then
    echo "usage (as root in disposable Linux QA): $0 NEW_DIRECTORY TIDEFSCTL KERNEL" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd -P)
binary=$(realpath -e -- "$2")
kernel=$(realpath -e -- "$3")
test -r "$binary" && test -r "$kernel" && test -c /dev/kvm
mkdir -m 700 -- "$1"
cd -- "$1"
sha256sum "$binary" "$here/init" "$here/fd-check.c" "$here/boot.py"
mkdir -p root/{bin,dev,sys,proc,backing,tmp,run,root,etc}
install "$binary" root/bin/tidefsctl
install /bin/busybox root/bin/busybox
ln -s busybox root/bin/sh
install "$here/init" root/init
cc -Wall -Wextra -Werror -O2 -static "$here/fd-check.c" -o root/bin/fd-check
ldd "$binary" > ldlibs
! grep -q 'not found' ldlibs
while read -r lib; do install -D "$lib" "root$lib"; done < <(awk '$3 ~ /^\// {print $3} $1 ~ /^\// {print $1}' ldlibs)
mod=$(modinfo -n ublk_drv)
case "$mod" in *.zst) zstd -dq -c "$mod" > root/ublk.ko;; *.ko) install -m 644 "$mod" root/ublk.ko;; *) exit 1;; esac
od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n' >root/test-key
(cd root; find . -print0 | cpio --null --quiet -o -H newc | gzip -1) > boot.gz
truncate -s272M member.raw
truncate -s128M backing.raw
printf 'label: gpt\nunit: sectors\n\nstart=2048, size=524288, type=linux\n' | sfdisk --quiet member.raw
mkfs.ext4 -q -b4096 -O verity backing.raw
python3 "$here/boot.py" "$kernel"
sha256sum write.console cold.console
