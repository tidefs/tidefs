#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
compare=$1
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
printf '%s\n' '(** val n : int **) let n = 1 + 2' 'let s = "two words"' > "$work/expected.ml"
printf '%s\n' '' '(** val n :' '  int **) let n = 1' '  + 2' 'let s = "two words"  ' > "$work/wrapped.ml"
"$compare" "$work/expected.ml" "$work/wrapped.ml"
refuse() {
  printf '%s\n' "(** val n : int **) $1" "$2" > "$work/changed.ml"
  status=0
  "$compare" "$work/expected.ml" "$work/changed.ml" > "$work/out" 2>&1 || status=$?
  if [ "$status" -ne 1 ]; then
    cat "$work/out" >&2
    echo "extraction comparator did not reject changed tokens (exit $status)" >&2
    exit 1
  fi
}
refuse 'let n = 1 - 2' 'let s = "two words"'
refuse 'letn = 1 + 2' 'let s = "two words"'
refuse 'let n = 1 + 2' 'let s = "twowords"'
printf '%s\n' 'let s = "unclosed' > "$work/invalid.ml"
status=0
"$compare" "$work/expected.ml" "$work/invalid.ml" > "$work/out" 2>&1 || status=$?
[ "$status" -eq 2 ] || { cat "$work/out" >&2; exit 1; }
echo 'Extraction comparison accepts wrapping and rejects token or literal drift'
