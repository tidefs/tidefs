#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Compare the LiteX queue's guest mapping with the Rust split-ring owner.
set -eu
here=$(cd "$(dirname "$0")" && pwd -P)
cd "$here/../../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-split-ring.XXXXXX")
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
python3 -B "$here/build.py" split_queue "$work/split.v"
iverilog -g2012 -Wall -o "$work/sim" -s queue_test "$work/split.v" "$here/queue_tb.sv"
cargo run --quiet --locked -p tidefs-frame-rtl-replay --example queue_vectors -- "$work"
(cd "$work" && vvp sim) >"$work/log" || { cat "$work/log" >&2; exit 1; }
cat "$work/log"
grep -qx 'PASSED 31 split-ring transactions' "$work/log"
grep -qx 'PASSED all 64 FUSE spans and rejected the 65th before payload DMA' "$work/log"
python3 -B "$here/build.py" virtio_card "$work/card.v"
iverilog -g2012 -Wall -o "$work/bar" -s card_test "$work/card.v" "$here/card_tb.sv"
cargo run --quiet --locked -p tidefs-frame-rtl-replay --example card_volume -- "$work/bar" >"$work/bar-log" || { cat "$work/bar-log" >&2; exit 1; }
cat "$work/bar-log"
grep -qx 'PASSED split FUSE headers, unused reply bytes and short grant refusal' "$work/bar-log"
grep -qx 'PASSED virtio BAR, three queues, IRQ suppression, isolation and reset' "$work/bar-log"
grep -qx 'PASSED file-backed block write, flush, read and reopen' "$work/bar-log"
grep -qx 'PASSED block DDR staging, corruption and reset drain' "$work/bar-log"
grep -qx 'PASSED MAC retry, stale and damaged frames, ordering and fence' "$work/bar-log"
grep -qx 'PASSED link loss after a write prefix and partial read staging' "$work/bar-log"
python3 -B "$here/build.py" payload_store "$work/store.v"
iverilog -g2012 -Wall -o "$work/extent" -s payload_test "$work/store.v" "$here/payload_tb.sv"
vvp "$work/extent" >"$work/extent-log" || { cat "$work/extent-log" >&2; exit 1; }
cat "$work/extent-log"
grep -qx 'PASSED DDR staging through 128 KiB and cancelled writes' "$work/extent-log"
