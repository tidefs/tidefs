#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# A control for the helper/runtime only. This never mounts or tests TideFS.
set -eu
[ "$#" -eq 1 ] || { echo "usage: $0 /path/to/built-xfstests" >&2; exit 2; }
suite=$(cd "$1" && pwd -P)
golden=$suite/tests/generic/007.out
helper=$suite/src/nametest
[ -x "$helper" ] && [ -r "$golden" ] || { echo 'missing nametest or generic/007.out' >&2; exit 2; }
base=$(mktemp -d /tmp/tidefs-nametest.XXXXXX)
trap 'rm -rf "$base"' EXIT
trap 'exit 2' HUP INT TERM
mkdir "$base/namespace"
awk 'BEGIN { for (i=1; i<=100; i++) print "nametest." i }' >"$base/names"
cd "$base/namespace"
# Keep stdio redirected, as in check; nametest mixes buffered printf and write.
printf '%s\n' 'QA output created by 007' >"$base/out"
if ! env -i PATH="$PATH" LC_ALL=C "$helper" -l "$base/names" -s 1 -i 100000 -z >>"$base/out" 2>&1; then
    echo 'nametest failed on the control filesystem; no TideFS verdict' >&2
    tail -n 8 "$base/out" >&2
    exit 2
fi
if ! cmp -s "$golden" "$base/out"; then
    echo 'control output differs from generic/007.out; no TideFS verdict' >&2
    echo 'If the operation totals differ, check that nametest uses xfstests libtest (lib/random.c), not libc random().' >&2
    diff -u "$golden" "$base/out" | head -n 24 >&2 || :
    exit 2
fi
cd "$base"
rmdir namespace || { echo 'nametest did not leave an empty control directory; no TideFS verdict' >&2; exit 2; }
echo 'nametest runtime control matched generic/007.out (not a TideFS result)'
