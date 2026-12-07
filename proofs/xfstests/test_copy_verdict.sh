#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# A helper that did not finish differs from a successful helper producing the
# wrong image. Keep the synthetic helpers and both fixtures off the test mount.
set -eu
observer=$1
base=$(mktemp -d)
trap 'rm -rf -- "$base"' EXIT
mkdir "$base/bin" "$base/missing" "$base/error"
for mode in missing error; do
    case $mode in missing) status=0;; error) status=1;; esac
    printf '#!/bin/sh\nexit %s\n' "$status" > "$base/bin/cp"
    chmod +x "$base/bin/cp"
    rc=0
    PATH="$base/bin:$PATH" "$observer" "$base/$mode" > "$base/log" 2>&1 || rc=$?
    case $mode in
        missing) [ "$rc" = 42 ] && grep -Fq 'expected entry is missing' "$base/log";;
        error) [ "$rc" != 0 ] && [ "$rc" != 42 ] && grep -Fq 'copy command failed' "$base/log";;
    esac || { cat "$base/log" >&2; echo "unexpected $mode verdict: $rc" >&2; exit 1; }
done
echo 'generic/001: missing copy is a mismatch; failed helper is incomplete'
