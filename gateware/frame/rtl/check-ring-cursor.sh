#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the proof and compare the emitted implementation with the actual RTL.
# --emit writes the generated module to stdout instead of comparing it.
set -eu
case $#:${1-} in 0:|1:--emit) ;; *) echo 'usage: check-ring-cursor.sh [--emit]' >&2; exit 2;; esac
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-ring-cursor.XXXXXX")
trap 'rm -rf "$work"' EXIT
cp "$here/../../../proofs/frame-join/RingCursor.v" "$here/EmitRingCursor.v" "$work/"
cd "$work"
coqc -q RingCursor.v >&2
coqc -q EmitRingCursor.v >&2
coqchk -silent RingCursor >&2
for theorem in cursor_history legal_commit hardware_gap candidate_fits; do
    printf 'Require Import RingCursor.\nPrint Assumptions %s.\n' "$theorem" > Audit.v
    coqc -q Audit.v > audit.log
    grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
done
python3 "$here/unquote.py" ring_cursor_rtl.out cursor > generated.sv
if [ "$#" = 1 ]; then cat generated.sv; else diff -u "$here/tidefs_ring_cursor.sv" generated.sv; fi
