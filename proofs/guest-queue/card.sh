#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-dma.XXXXXX")
trap 'rm -rf "$work"' EXIT
for top in management attachment pcie_call pcie_serve pcie_flr dma_arbiter dma_window dma_control tx_seal rx_seal frame_drain frame_choice file_exchange file_control file_header file_error queue_dma queue_commit function_state queue_beat block_span file_span queue_interrupt block_plan block_control ddr_layout payload_control volume_control link_control mac_capture; do
    python3 -B gateware/frame/rtl/build.py "$top" "$work/$top.v"
done
check() {
    yosys -p "read_verilog -sv $3;
        prep -flatten -top $1; check -assert;
        sat -verify -seq 2 -set-at 1 $2 1 -prove-skip 1 -prove invariant 1 -prove transition 1;
        sat -verify -seq 2 -set-at 1 invariant 1 -prove-skip 1 -prove invariant 1 -prove transition 1"
}
dma="$work/queue_dma.v $work/queue_commit.v proofs/guest-queue/CardDma.sv"
check dma_step cold_reset "$dma"
check publish_step clear "$dma"
requester=proofs/guest-queue/Requester.sv
check arbiter_step cold_reset "$work/dma_arbiter.v $requester"
check lane_step cold_reset "$work/dma_control.v $requester"
yosys -p "read_verilog -sv $work/dma_window.v $requester;
    prep -flatten -top window_check; check -assert; sat -verify -prove invariant 1"
check management_step cold_reset "$work/management.v proofs/guest-queue/Management.sv"
check attachment_step cold_reset "$work/attachment.v proofs/guest-queue/Attachment.sv"
for step in call_step serve_step flr_step; do
    check "$step" cold_reset "$work/pcie_call.v $work/pcie_serve.v $work/pcie_flr.v proofs/guest-queue/PcieClock.sv"
done
for step in slot_step tx_seal_step rx_seal_step drain_step; do
    check "$step" cold_reset "$work/tx_seal.v $work/rx_seal.v $work/frame_drain.v proofs/guest-queue/MacClock.sv"
done
yosys -p "read_verilog -sv $work/function_state.v $work/queue_beat.v $work/block_span.v $work/file_span.v $work/queue_interrupt.v proofs/guest-queue/FunctionState.sv;
    script proofs/guest-queue/FunctionState.ys"
yosys -p "read_verilog -sv $work/block_plan.v $work/block_control.v proofs/guest-queue/BlockService.sv;
    script proofs/guest-queue/BlockService.ys"
yosys -p "read_verilog -sv $work/ddr_layout.v $work/payload_control.v $work/volume_control.v proofs/guest-queue/Payload.sv;
    script proofs/guest-queue/Payload.ys"
yosys -p "read_verilog -sv $work/link_control.v $work/mac_capture.v proofs/guest-queue/Link.sv;
    script proofs/guest-queue/Link.ys"
yosys -p "read_verilog -sv $work/file_control.v $work/file_header.v $work/file_error.v proofs/guest-queue/File.sv;
    script proofs/guest-queue/File.ys"
yosys -p "read_verilog -sv $work/frame_choice.v $work/file_exchange.v proofs/guest-queue/FileLink.sv;
    script proofs/guest-queue/FileLink.ys"
