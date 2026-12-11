#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run inside an isolated Linux test guest, with no imported pools.
set -eu
umask 077
case ${1-}:${2-} in /*:/*) ;; *) echo 'usage: directory-trace.sh /absolute/tidefsctl /absolute/new-work-dir' >&2; exit 2;; esac
test "$#" -eq 2 && test "$(id -u)" = 0 && test -x "$1"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -- "$2"
work=$(realpath "$2")
cc -std=c11 -O2 -Wall -Wextra -Werror -o "$work/consumer" "$here/directory-timing.c"
sha256sum "$1" "$work/consumer" "$here/voter.py" "$here/directory-trace.py"
for arm in off on; do
    rc=0
    if [ "$arm" = on ]; then trace=1; else trace=0; fi
    TIDEFS_TEST_DIRECTORY_TRACE=$trace PYTHONDONTWRITEBYTECODE=1 timeout 300 \
        unshare --mount --net --propagation private sh -c '
            set -eu
            mount -t tmpfs -o mode=0755 tmpfs /run
            exec python3 "$1" "$2" "$3" --mounted --directory-timing configured --directory-probe "$4"
        ' sh "$here/voter.py" "$1" "$work/$arm" "$work/consumer" >"$work/$arm.log" 2>&1 || rc=$?
    cat "$work/$arm.log"
    test "$rc" = 0
    if [ "$arm" = on ]; then
        python3 -I -B "$here/directory-trace.py" "$work/$arm/holder-1.log"
    else
        ! grep -q '^directory-trace ' "$work/$arm/holder-1.log"
    fi
    sha256sum "$work/$arm.log" "$work/$arm/holder-1.log"
done
