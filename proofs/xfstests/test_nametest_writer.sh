#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check publication with ten operations on one name, outside TideFS.
set -eu
helper=${1:?expected an absolute path to the patched nametest executable}
case $helper in /*) ;; *) exit 2 ;; esac
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
work=$(cd -- "$work" && pwd -P)
mkdir -- "$work/ns"
cd -- "$work/ns"
printf 'nametest.1\n' > "$work/names"
run() { "$helper" -l "$work/names" -s 1 -i 10 -z; }
unset TIDEFS_NAMETEST_TRACE
run > "$work/plain"
export TIDEFS_NAMETEST_TRACE="$work/history"
run > "$work/observed"
cmp "$work/plain" "$work/observed"
test "$(tail -n 1 "$work/history")" = 'end empty'
test ! -e "$work/history.part"
rm -- "$work/history"

# Simulate a full output device: the workload creates only empty files, but
# writing the buffered trace fails. Ignore SIGXFSZ so stdio sees the error.
(trap '' XFSZ; ulimit -f 0; run >/dev/null)
test ! -e "$work/history" && test ! -e "$work/history.part" || exit 1

# Do not follow an existing partial file, or discard a foreign rename target.
printf 'keep\n' > "$work/sentinel"
ln -s "$work/sentinel" "$work/history.part"
run > "$work/not-opened"
cmp "$work/plain" "$work/not-opened"
test ! -e "$work/history" && test -L "$work/history.part" || exit 1
test "$(cat "$work/sentinel")" = keep
rm -- "$work/history.part"
mkdir -- "$work/history"
run > "$work/not-published"
cmp "$work/plain" "$work/not-published"
test -d "$work/history" && test ! -e "$work/history.part" || exit 1
echo 'generic/007: clean trace published, open/write/rename faults produced no witness'
