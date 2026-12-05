#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the implementation-side receipt substep against FrameJoin, without a board.
set -eu
if [ "$#" -ne 1 ]; then echo 'usage: check.sh KOIKA_COQ_DIR' >&2; exit 2; fi
koika=$(cd "$1" && pwd -P)
src=$(cd "$(dirname "$0")" && pwd -P)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-receipt-proof.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
cp "$src/FrameJoin.v" "$src/ReceiptRefinement.v" "$src/../../gateware/frame/ReceiptMatch.v" "$scratch/"
cd "$scratch"
for m in FrameJoin ReceiptMatch ReceiptRefinement; do coqc -q -R "$koika" Koika "$m.v"; done
coqchk -silent -R "$koika" Koika ReceiptRefinement
for thm in match_true_iff latch_exact receipt_tick_refines; do
  printf 'Require Import ReceiptRefinement.\nPrint Assumptions %s.\n' "$thm" > Audit.v
  coqc -q -R "$koika" Koika Audit.v > audit.log
  grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
  echo "Checked $thm (closed under the global context)"
done
