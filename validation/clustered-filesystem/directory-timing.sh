#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Three arms on one isolated Linux guest. Never use an existing pool or vdev.
set -eu
umask 077
case ${1-}:${2-} in /*:/*) ;; *) echo 'usage: directory-timing.sh /absolute/tidefsctl /absolute/new-work-dir' >&2; exit 2;; esac
test "$#" -eq 2 && test "$(id -u)" = 0 && test -x "$1"
test "${TIDEFS_TEST_ISOLATED_ZFS-}" = 1
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -- "$2"
work=$(realpath "$2")
cli=$1
name=tfsd_$(printf '%s' "$work" | sha256sum | cut -c1-16)
own_pool=
cleanup() {
    if [ -n "$own_pool" ]; then zpool destroy "$name"; fi
}
trap cleanup EXIT
mkdir "$work/zfs"
for n in 1 2 3; do truncate -s 256M "$work/zfs/leaf-$n"; done
cc -std=c11 -O2 -Wall -Wextra -Werror -o "$work/directory-timing" "$here/directory-timing.c"
sha256sum "$cli" "$work/directory-timing" "$here/directory-timing.c" "$here/voter.py"
uname -r; zfs version
zpool create -o ashift=12 -o cachefile=none -O mountpoint=none \
    "$name" mirror "$work/zfs/leaf-1" "$work/zfs/leaf-2" "$work/zfs/leaf-3"
own_pool=1
zfs create -o mountpoint="$work/zfs/mount" -o atime=off -o compression=off \
    -o dedup=off -o sync=standard "$name/dir"
zpool status -P "$name"
python3 - "$work/zfs/mount" <<'PY'
import os
import sys
from pathlib import Path
mount = Path(sys.argv[1])
for i in range(13):
    with (mount / (f'g{i:02d}-' + 'x' * 246)).open('xb') as f:
        os.fsync(f.fileno())
with (mount / 'source').open('xb') as f:
    f.write(b'canonical filesystem seed contents' * 13)
    f.flush()
    os.fsync(f.fileno())
fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
try:
    os.fsync(fd)
finally:
    os.close(fd)
PY
zpool sync "$name"
run() {
    round=$1 arm=$2
    log=$work/$round-$arm.log
    rc=0
    case $arm in
        zfs) "$work/directory-timing" "$work/zfs/mount" >"$log" 2>&1 || rc=$?;;
        configured|no-policy)
            PYTHONDONTWRITEBYTECODE=1 timeout 300 unshare --mount --net --propagation private sh -c '
                set -eu
                mount -t tmpfs -o mode=0755 tmpfs /run
                exec python3 "$1" "$2" "$3" --mounted --directory-timing "$4" --directory-probe "$5"
            ' sh "$here/voter.py" "$cli" "$work/$round-$arm" "$arm" "$work/directory-timing" >"$log" 2>&1 || rc=$?;;
    esac
    printf '%s %s\n' "$round" "$arm"
    cat "$log"
    sha256sum "$log"
    return "$rc"
}
for order in 'configured no-policy zfs' 'no-policy zfs configured' 'zfs configured no-policy'; do
    round=$((${round:-0} + 1))
    for arm in $order; do run "$round" "$arm"; done
done
cleanup
own_pool=
if zpool list -H -o name "$name" >/dev/null 2>&1; then exit 1; fi
