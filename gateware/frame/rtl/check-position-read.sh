#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the proof and compare the emitted implementation with the actual RTL.
# --rtl, --rust or --sample prints one checked output.
set -eu
case $#:${1-} in 0:|1:--rtl|1:--rust|1:--sample) ;; *) echo 'usage: check-position-read.sh [--rtl|--rust|--sample]' >&2; exit 2;; esac
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-position-read.XXXXXX")
trap 'rm -rf "$work"' EXIT
cp "$here/../../../proofs/frame-join/PositionRead.v" "$here/EmitPositionRead.v" "$work/"
cp "$here/../../../proofs/frame-join/PositionSample.v" "$here/EmitPositionSample.v" "$work/"
cd "$work"
coqc -q PositionRead.v >&2
coqc -q EmitPositionRead.v >&2
coqc -q PositionSample.v >&2
coqc -q EmitPositionSample.v >&2
coqchk -silent PositionRead PositionSample >&2
for theorem in host_word no_alias read_exact refusal_zero ordered_sample reject_regression no_partial_value pair_fits bounded_observation; do
    printf 'Require Import PositionRead PositionSample.\nPrint Assumptions %s.\n' "$theorem" > Audit.v
    coqc -q Audit.v > audit.log
    grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
done
python3 "$here/unquote.py" position_rtl.out position > generated.sv
python3 "$here/unquote.py" position_rust.out position-rust > generated.inc
python3 "$here/unquote.py" position_sample.out sample-rust > sample.inc
case ${1-} in
    --rtl) cat generated.sv;;
    --rust) cat generated.inc;;
    --sample) cat sample.inc;;
    *) diff -u "$here/tidefs_position_read.sv" generated.sv
       diff -u "$here/../../../crates/tidefs-local-member/src/position_words.inc" generated.inc
       diff -u "$here/../../../crates/tidefs-local-member/src/position_sample.inc" sample.inc;;
esac
