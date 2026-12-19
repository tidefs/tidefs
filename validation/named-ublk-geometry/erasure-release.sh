#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '37%.0s' {1..32})
if [[ $# != 2 ]]; then
    echo 'usage: erasure-release.sh INSTALLED_TIDEFSCTL PRIVATE_SCRATCH' >&2
    exit 2
fi
cli=$(realpath -e -- "$1")
scratch=$(realpath -e -- "$2")
test -f "$cli" && test -x "$cli" && test -d "$scratch"
[[ $(id -u) == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
test -c /dev/ublk-control && test -c /dev/fuse && test -d /run/tidefs
mount --make-rprivate /
mount -t tmpfs -o size=8m,mode=700 tmpfs /run/tidefs
trap 'umount /run/tidefs' EXIT
umask 077
sha256sum "$cli"
runner=$(dirname "$(realpath -e -- "$0")")/erasure-release.py
for profile in strict writeback; do
    case_dir=$(mktemp -d "$scratch/erasure-release.$profile.XXXXXXXX")
    printf 'CASE %s\n' "$case_dir"
    python3 -I -u "$runner" "$case_dir" "$cli" "$profile"
done
