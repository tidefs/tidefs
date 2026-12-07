#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Write only the generated SystemVerilog to stdout (diagnostics go to stderr).
set -eu
if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then echo 'usage: emit.sh KOIKA_COQ_DIR [frame|round]' >&2; exit 2; fi
case ${2-frame} in
  frame) src=FrameCheck; emitter=EmitFrameCheck; output=frame_rtl.out ;;
  round) src=FrameHash; emitter=EmitHashRound; output=round_rtl.out ;;
  *) echo 'expected frame or round' >&2; exit 2 ;;
esac
koika=$(cd "$1" && pwd -P)
here=$(cd "$(dirname "$0")" && pwd -P)
build=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-frame-rtl.XXXXXX")
trap 'rm -rf "$build"' EXIT
cp "$here/../$src.v" "$here/$emitter.v" "$build/"
cd "$build"
coqc -q -R "$koika" Koika "$src.v" >&2
coqc -q -R "$koika" Koika "$emitter.v" >&2
python3 "$here/unquote.py" "$output" "${2-frame}"
