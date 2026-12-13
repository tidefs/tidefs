#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Compare the LiteX queue's guest mapping with the Rust split-ring owner.
set -eu
if [ "$#" = 2 ] && [ "$1" = --xc7 ]; then
    src=$(cd "$2/verilog/src" && pwd -P) &&
        test -r "$src/glbl.v" && test -r "$src/unisims/RAMB36E1.v" || {
        echo "expected the Xilinx UNISIM Verilog library in $2/verilog/src" >&2
        exit 2
    }
elif [ "$#" != 0 ]; then
    echo "usage: $0 [--xc7 XilinxUnisimLibrary]" >&2
    exit 2
fi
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
grep -qx 'PASSED every block header split and shared status on success and error' "$work/log"
grep -qx 'PASSED all 64 FUSE spans and rejected the 65th before payload DMA' "$work/log"
python3 -B "$here/build.py" mac_bridge "$work/mac.v"
iverilog -g2012 -Wall -o "$work/mac" -s mac_test "$work/mac.v" "$here/mac_tb.sv"
vvp "$work/mac" >"$work/mac-log" || { cat "$work/mac-log" >&2; exit 1; }
cat "$work/mac-log"
grep -qx 'PASSED MAC clock crossings, stalls, overload, malformed frames and reset' "$work/mac-log"
python3 -B "$here/build.py" virtio_card "$work/card.v"
if [ "$#" = 2 ]; then
    map_xc7() {
        (cd "$work" && yosys -p "read_verilog $1.v;
            synth_xilinx -top tidefs_$2 -family xc7 -flatten -noiopad -noclkbuf;
            check -assert; scc -expect 0; write_json $1.json;
            write_verilog -noattr -noexpr $1-xc7.v")
    }
    # Fail on a broken parity mapping before synthesizing the full card.
    # Yosys 0.33 cells_sim.v has only an empty RAMB36E1 declaration.
    map_xc7 mac mac_bridge
    iverilog -g2012 -Ttyp -s glbl -s mac_test -y "$src/unisims" -o "$work/mac-xc7" \
        "$src/glbl.v" "$work/mac-xc7.v" "$here/mac_tb.sv"
    vvp "$work/mac-xc7" >"$work/mac-xc7-log" || { cat "$work/mac-xc7-log" >&2; exit 1; }
    diff -u "$work/mac-log" "$work/mac-xc7-log"
    map_xc7 card virtio_card
    python3 -B "$here/check_xc7.py" "$work/card.json"
fi
iverilog -g2012 -Wall -o "$work/bar" -s card_test "$work/card.v" "$here/card_tb.sv"
python3 -B "$here/build.py" join_slot "$work/join.v"
iverilog -g2012 -Wall -o "$work/join" -s verify_io_test "$work/join.v" "$here/verify_io_tb.sv"
cargo run --quiet --locked -p tidefs-frame-rtl-replay --example rtl_join -- "$work/join" --card "$work/bar" >"$work/bar-log" || { cat "$work/bar-log" >&2; exit 1; }
cat "$work/bar-log"
grep -qx 'PASSED Wishbone load, lock, owner isolation, key read refusal and abort' "$work/bar-log"
grep -qx 'PASSED independent attachment replacement during block DMA and file sync' "$work/bar-log"
grep -qx 'PASSED PCIe stopped clocks, held BAR reply, independent FLR and read-to-clear' "$work/bar-log"
grep -qx 'PASSED shared DMA stalls, split read failure, posted writes and quarantine' "$work/bar-log"
grep -qx 'PASSED split FUSE headers, unused reply bytes and short grant refusal' "$work/bar-log"
grep -qx 'PASSED file DDR staging, wrong ID, corruption and reset drain' "$work/bar-log"
grep -qx 'PASSED virtio BAR, three queues, IRQ suppression, isolation and reset' "$work/bar-log"
grep -qx 'PASSED file-backed block write, flush, read and reopen' "$work/bar-log"
grep -qx 'PASSED FUSE MAC retry and forget while ordinary and block queues stalled' "$work/bar-log"
grep -qx 'PASSED file fence, stale response and recovered read through both MAC and DDR' "$work/bar-log"
grep -qx 'PASSED file-backed FUSE write, sync, forget, retry and reopen' "$work/bar-log"
grep -qx 'PASSED split block framing and used length on failed reads' "$work/bar-log"
grep -qx 'PASSED block DDR staging, corruption and reset drain' "$work/bar-log"
grep -qx 'PASSED MAC retry, stale and damaged frames, ordering and fence' "$work/bar-log"
grep -qx 'PASSED link loss after a write prefix and partial read staging' "$work/bar-log"
extent() {
    top=$1
    shift
    python3 -B "$here/build.py" "$top" "$work/$top.v"
    iverilog -g2012 -Wall "$@" -o "$work/$top" -s payload_test "$work/$top.v" "$here/payload_tb.sv"
    vvp "$work/$top" >"$work/$top.log" || { cat "$work/$top.log" >&2; exit 1; }
    cat "$work/$top.log"
}
extent payload_store
grep -qx 'PASSED DDR staging through 128 KiB and cancelled writes' "$work/payload_store.log"
extent file_payload_store -DFILE_FRAME
grep -qx 'PASSED DDR staging through 132 KiB and damaged page 33' "$work/file_payload_store.log"
