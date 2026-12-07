#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the proof and compare the emitted implementation with the actual RTL.
# --emit writes the generated module to stdout instead of comparing it.
set -eu
case $#:${1-} in 0:|1:--emit) ;; *) echo 'usage: check-read-credits.sh [--emit]' >&2; exit 2;; esac
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-read-credits.XXXXXX")
trap 'rm -rf "$work"' EXIT
cp "$here/../../../proofs/frame-join/ReadCredits.v" "$here/EmitReadCredits.v" "$work/"
cd "$work"
coqc -q ReadCredits.v >&2
coqc -q EmitReadCredits.v >&2
coqchk -silent ReadCredits >&2
for theorem in credit_history drained_iff_no_debt request_iff_room reset_clears_validity; do
    printf 'Require Import ReadCredits.\nPrint Assumptions %s.\n' "$theorem" > Audit.v
    coqc -q Audit.v > audit.log
    grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
done
python3 "$here/unquote.py" read_credits_rtl.out credits > generated.sv
if [ "$#" = 1 ]; then cat generated.sv; else diff -u "$here/tidefs_read_credits.sv" generated.sv; fi
