#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# TMPDIR must admit the file member; no board or Coq installation required.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-rtl-join.XXXXXX")
trap 'rm -rf "$work"' EXIT
for top in ring_cursor stage_reader join_slot; do
  python3 -B "$here/build.py" "$top" "$work/$top.v"
done
check() {
  iverilog -g2012 -Wall -s "${1}_test" -o "$work/$1.vvp" "$work/$2.v" "$here/${1}_tb.sv"
  vvp "$work/$1.vvp"
}
check command_producer ring_cursor
check read_drain stage_reader
check lifecycle_fault join_slot
check watermark join_slot
iverilog -g2012 -Wall -s verify_io_test -o "$work/verify.vvp" "$work/join_slot.v" "$here/verify_io_tb.sv"
cd "$here/../../.."
cargo run --quiet --locked -p tidefs-frame-rtl-replay --example rtl_join -- "$work/verify.vvp"
