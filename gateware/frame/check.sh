#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the locally generated Coq file, not input from an untrusted source.
set -eu
if [ "$#" -ne 2 ]; then echo 'usage: check.sh KOIKA_COQ_DIR GENERATED_VECTORS.v' >&2; exit 2; fi
koika=$(cd "$1" && pwd -P)
test -f "$koika/CompilerCorrectness/Correctness.vo"
src=$(cd "$(dirname "$0")" && pwd -P)
build=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-frame-check.XXXXXX")
trap 'rm -rf "$build"' EXIT
for m in FrameCheck FrameReplay FrameHash HashCircuit HashReplay; do cp "$src/$m.v" "$build/"; done
cp "$2" "$build/FrameVectors.v"
cd "$build"
# Do not silently pass an empty or truncated vector stream.
grep -qx 'Definition frame_vectors_complete := true.' FrameVectors.v
grep -q '^Definition engine_payload_4032 ' FrameVectors.v
for m in FrameCheck FrameReplay FrameHash HashCircuit HashReplay FrameVectors; do coqc -q -R "$koika" Koika "$m.v"; done
coqchk -silent -R "$koika" Koika HashCircuit FrameVectors
for thm in decide_success_iff padding_clean_iff hash_tick_compiles; do
  printf 'Require Import FrameCheck HashCircuit.\nPrint Assumptions %s.\n' "$thm" > Assumptions.v
  coqc -q -R "$koika" Koika Assumptions.v > assumptions.txt
  cat assumptions.txt
  grep -qx 'Closed under the global context' assumptions.txt
done
echo "Checked $(grep -c '^Example ' FrameVectors.v) comparator cases and $(grep -c '^Definition engine_' FrameVectors.v) scheduled engine traces."
