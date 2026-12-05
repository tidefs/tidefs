#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the locally generated Coq file, not input from an untrusted source.
set -eu
if [ "$#" -ne 2 ]; then echo 'usage: check.sh KOIKA_COQ_DIR GENERATED_VECTORS.v' >&2; exit 2; fi
koika=$(cd "$1" && pwd -P)
test -f "$koika/CircuitSemantics.vo"
src=$(cd "$(dirname "$0")" && pwd -P)
build=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-frame-check.XXXXXX")
trap 'rm -rf "$build"' EXIT
cp "$src/FrameCheck.v" "$src/FrameReplay.v" "$build/"
cp "$2" "$build/FrameVectors.v"
cd "$build"
# Do not silently pass an empty or truncated vector stream.
grep -qx 'Definition frame_vectors_complete := true.' FrameVectors.v
for m in FrameCheck FrameReplay FrameVectors; do coqc -q -R "$koika" Koika "$m.v"; done
coqchk -silent -R "$koika" Koika FrameCheck FrameVectors
for thm in decide_success_iff padding_clean_iff; do
  printf 'Require Import FrameCheck.\nPrint Assumptions %s.\n' "$thm" > Assumptions.v
  coqc -q -R "$koika" Koika Assumptions.v > assumptions.txt
  cat assumptions.txt
  grep -qx 'Closed under the global context' assumptions.txt
done
echo "Checked $(grep -c '^Example ' FrameVectors.v) frame cases."
