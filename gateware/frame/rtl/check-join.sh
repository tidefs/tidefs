#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# TMPDIR must admit the file member; no board or Coq installation required.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-rtl-join.XXXXXX")
trap 'rm -rf "$work"' EXIT
set -- "$here/tidefs_position_read.sv" "$here/tidefs_abort_registers.sv" "$here/tidefs_ring_cursor.sv" "$here/tidefs_read_credits.sv" "$here/tidefs_join_completion.sv" "$here/tidefs_stage_reader.sv" "$here/tidefs_join_dispatch.sv" \
    "$here/tidefs_frame_verify.sv" "$here/tidefs_frame_check.sv" \
    "$here/tidefs_frame_hash.sv" "$here/tidefs_hash_round.sv"
iverilog -g2012 -Wall -s command_producer_test -o "$work/producer.vvp" "$here/command_producer_tb.sv" "$here/tidefs_ring_cursor.sv"
vvp "$work/producer.vvp"
iverilog -g2012 -Wall -s read_drain_test -o "$work/drain.vvp" "$here/read_drain_tb.sv" "$here/tidefs_stage_reader.sv" "$here/tidefs_read_credits.sv"
vvp "$work/drain.vvp"
iverilog -g2012 -Wall -s lifecycle_fault_test -o "$work/lifecycle.vvp" "$here/lifecycle_fault_tb.sv" "$@"
vvp "$work/lifecycle.vvp"
iverilog -g2012 -Wall -s watermark_test -o "$work/watermark.vvp" "$here/watermark_tb.sv" "$@"
vvp "$work/watermark.vvp"
iverilog -g2012 -Wall -s verify_io_test -o "$work/verify.vvp" "$here/verify_io_tb.sv" "$@"
cd "$here/../../.."
cargo run --quiet --locked -p tidefs-frame-rtl-replay --example rtl_join -- "$work/verify.vvp"
