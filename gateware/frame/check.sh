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
modules="FrameCheck FrameReplay FrameHash HashCircuit HashReplay ReceiptMatch FrameVerify VerifyCircuit VerifyReplay JoinReplay StartReplay BeatBoundary"
for m in $modules; do cp "$src/$m.v" "$build/"; done
cp "$2" "$build/FrameVectors.v"
cp "$src/rtl/EmitFrameCheck.v" "$src/rtl/EmitHashRound.v" "$src/rtl/HashClockTrace.v" "$build/"
cd "$build"
# Do not silently pass an empty or truncated vector stream.
grep -qx 'Definition frame_vectors_complete := true.' FrameVectors.v
grep -q '^Definition engine_payload_4032 ' FrameVectors.v
grep -q '^Definition verify_wrong_digest_31 ' FrameVectors.v
for m in $modules EmitFrameCheck EmitHashRound HashClockTrace FrameVectors; do coqc -q -R "$koika" Koika "$m.v"; done
# The checked-in standalone RTL must be exactly what the current circuit emits.
python3 "$src/rtl/unquote.py" frame_rtl.out > frame.sv
cmp frame.sv "$src/rtl/tidefs_frame_check.sv"
python3 "$src/rtl/unquote.py" round_rtl.out round > round.sv
cmp round.sv "$src/rtl/tidefs_hash_round.sv"
python3 "$src/rtl/replay.py" FrameVectors.v
python3 "$src/rtl/clock_replay.py" clock_trace.out
"$src/rtl/check-join.sh"
# Keep the real file session in Rust while Coq reports sampled start pins.
# Generate the receipt vectors only after the session has observed admission.
(cd "$src/../.." && cargo run --quiet --locked -p tidefs-local-member --example join_vector -- "$koika" "$build") > JoinVector.v
grep -qx 'Definition join_vector_complete := true.' JoinVector.v
grep -q '^Definition from_file := histories ' JoinVector.v
coqc -q -R "$koika" Koika JoinVector.v
coqchk -silent -R "$koika" Koika HashCircuit VerifyCircuit BeatBoundary FrameVectors StartVector NextVector LastVector JoinVector
for thm in decide_success_iff padding_clean_iff hash_tick_compiles verify_tick_compiles; do
  printf 'Require Import FrameCheck HashCircuit VerifyCircuit.\nPrint Assumptions %s.\n' "$thm" > Assumptions.v
  coqc -q -R "$koika" Koika Assumptions.v > assumptions.txt
  cat assumptions.txt
  grep -qx 'Closed under the global context' assumptions.txt
done
echo "Checked $(grep -c '^Example ' FrameVectors.v) comparator cases, $(grep -c '^Definition engine_' FrameVectors.v) hash traces and $(grep -c '^Definition verify_' FrameVectors.v) verifier traces, plus file-backed receipt join histories."
