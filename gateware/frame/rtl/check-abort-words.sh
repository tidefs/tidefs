#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
case $#:${1-} in 0:|1:--emit) ;; *) echo 'usage: check-abort-words.sh [--emit]' >&2; exit 2;; esac
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-abort-words.XXXXXX")
trap 'rm -rf "$work"' EXIT
cp "$here/../../../proofs/frame-join/AbortWords.v" "$here/EmitAbortWords.v" "$work/"
cd "$work"
coqc -q AbortWords.v >&2
coqc -q EmitAbortWords.v >&2
coqchk -silent AbortWords >&2
for theorem in abort_history clear_erases_prefix fired_once pair_fits; do
    printf 'Require Import AbortWords.\nPrint Assumptions %s.\n' "$theorem" > Audit.v
    coqc -q Audit.v > audit.log
    grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
done
python3 "$here/unquote.py" abort_words_rtl.out abort > generated.sv
if [ "$#" = 1 ]; then cat generated.sv; else diff -u "$here/tidefs_abort_registers.sv" generated.sv; fi
