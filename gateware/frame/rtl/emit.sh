#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Write only the generated SystemVerilog to stdout (diagnostics go to stderr).
set -eu
if [ "$#" -ne 1 ]; then echo 'usage: emit.sh KOIKA_COQ_DIR' >&2; exit 2; fi
koika=$(cd "$1" && pwd -P)
here=$(cd "$(dirname "$0")" && pwd -P)
build=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-frame-rtl.XXXXXX")
trap 'rm -rf "$build"' EXIT
cp "$here/../FrameCheck.v" "$here/EmitFrameCheck.v" "$build/"
cd "$build"
coqc -q -R "$koika" Koika FrameCheck.v >&2
coqc -q -R "$koika" Koika EmitFrameCheck.v >&2
python3 "$here/unquote.py" frame_rtl.out
