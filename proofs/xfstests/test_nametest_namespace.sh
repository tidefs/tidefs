#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run the patched row and its real exit trap. Never mount or invoke nametest.
set -eu
suite=$(cd -- "${1:?expected a patched xfstests tree}" && pwd -P)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
work=$(cd -- "$work" && pwd -P)
cd -- "$work"
mkdir common src
cp "$suite/common/preamble" common/
: > common/filter
cat >common/rc <<'STUB'
tmp=$RESULT_DIR/input
_supported_fs() { :; }
_require_test() { :; }
_fail() { echo "$*" >&2; status=1; exit 1; }
cd() {
    if [[ ${!#} == "$TEST_DIR/007" ]]; then
        case $fault in cd_error) return 1;; cd_noop) return 0;; esac
    fi
    builtin cd "$@"
}
STUB
printf '#!%s\n' "$(type -P bash)" >src/nametest
cat >>src/nametest <<'STUB'
set -eu
echo ran >> "$RESULT_DIR/calls"
[[ . -ef "$TEST_DIR/007" && $# == 7 && $1 == -l && $3 == -s && $4 == 1 && $5 == -i && $6 == 100000 && $7 == -z ]]
awk '$0 != "nametest." NR { bad=1 } END { exit bad || NR != 100 }' "$2"
case $TIDEFS_CAPTURE_NAMETEST in
    1) [[ $TIDEFS_NAMETEST_TRACE == "$RESULT_DIR/007.nametest" && ! -e $TIDEFS_NAMETEST_TRACE && ! -e $TIDEFS_NAMETEST_TRACE.part ]] ;;
    0) [[ -z ${TIDEFS_NAMETEST_TRACE-} ]] ;;
esac
case $fault in
    residue) touch unexpected ;;
    replace) mv -- "$TEST_DIR/007" "$TEST_DIR/original"; mkdir -- "$TEST_DIR/007" ;;
    helper_error) exit 7 ;;
esac
STUB
chmod +x src/nametest

for fault in clean no_capture occupied symlink cd_error cd_noop residue replace helper_error; do
    result=$work/$fault; pool="$result/test dir"; row=$pool/007
    mkdir -p -- "$pool"
    case $fault in
        occupied) mkdir -- "$row"; touch "$row/keep" ;;
        symlink) mkdir "$result/other"; touch "$result/other/keep"; ln -s "$result/other" "$row" ;;
    esac
    capture=1; [ "$fault" != no_capture ] || capture=0
    if [ "$capture" = 1 ]; then touch "$result/007.nametest" "$result/007.nametest.part"; fi
    rc=0
    env -i PATH="$PATH" LC_ALL=C RESULT_DIR="$result" TEST_DIR="$pool" fault="$fault" \
        TIDEFS_CAPTURE_NAMETEST="$capture" bash "$suite/tests/generic/007" >"$result/log" 2>&1 || rc=$?
    case $fault in clean|no_capture) expected=0;; *) expected=1;; esac
    if [ "$rc" != "$expected" ]; then cat "$result/log" >&2; echo "$fault: unexpected exit $rc" >&2; exit 1; fi
    case $fault in
        occupied|symlink|cd_error|cd_noop) [ ! -e "$result/calls" ] ;;
        *) [ "$(cat "$result/calls")" = ran ] ;;
    esac
    case $fault in
        clean|no_capture|helper_error) [ ! -e "$row" ] ;;
        occupied) [ -f "$row/keep" ] ;;
        symlink) [ -L "$row" ] && [ -f "$result/other/keep" ] || exit 1 ;;
        cd_error|cd_noop) [ -d "$row" ] ;;
        residue) [ -f "$row/unexpected" ] ;;
        replace) [ -d "$row" ] && [ -d "$pool/original" ] || exit 1 ;;
    esac
done
echo 'generic/007: nine host directory controls passed; no real nametest or mount'
