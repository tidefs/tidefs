#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Elaborate one LiteX module for the verifier testbenches or synthesis."""

import argparse
from pathlib import Path

from litex.gen.fhdl import verilog
from migen import ClockDomain, Signal

from board import BoardCard
from block import BlockControl, BlockPlan, VolumeControl
from ddr_sim import DdrSim
from dram import DramControl, DramFrame
from file_link import FileExchange, FrameChoice
from files import FileControl, FileError, FileHeader
from frame import FrameCheck, FrameHash
from join import JoinSlot
from link import Attachment, LinkControl, MacCapture
from mac import FrameDrain, MacBridge, RxSeal, TxSeal
from management import Management
from payload import PayloadControl, PayloadStore
from pcie import PcieCall, PcieFlr, PcieServe
from ports import RingCursor, StageReader
from requester import DmaArbiter, DmaControl, DmaWindow
from virtio import DdrLayout, FunctionState, VirtioCard
from virtqueue import BlockSpan, FileSpan, QueueBeat, QueueCommit, QueueDma, QueueInterrupt, SplitQueue


TOPS = dict(management=Management, pcie_call=PcieCall, pcie_serve=PcieServe, pcie_flr=PcieFlr,
            dma_arbiter=DmaArbiter, dma_control=DmaControl, dma_window=DmaWindow,
            mac_bridge=MacBridge, tx_seal=TxSeal, rx_seal=RxSeal, frame_drain=FrameDrain,
            frame_choice=FrameChoice, file_exchange=FileExchange,
            file_control=FileControl, file_header=FileHeader, file_error=FileError,
            attachment=Attachment, link_control=LinkControl, mac_capture=MacCapture,
            payload_control=PayloadControl, payload_store=PayloadStore,
            file_payload_store=lambda: PayloadStore(file_frame=True), volume_control=VolumeControl,
            block_plan=BlockPlan, block_control=BlockControl,
            queue_beat=QueueBeat, queue_interrupt=QueueInterrupt,
            block_span=BlockSpan, file_span=FileSpan,
            virtio_card=VirtioCard, board_card=BoardCard, ddr_layout=DdrLayout, ddr_sim=DdrSim, function_state=FunctionState,
            split_queue=SplitQueue, queue_dma=QueueDma, queue_commit=QueueCommit,
            dram_control=DramControl, dram_frame=DramFrame, join_slot=JoinSlot,
            frame_hash=FrameHash, frame_check=FrameCheck,
            ring_cursor=RingCursor, stage_reader=StageReader)


def build(top, path, wide_ddr=False):
    if wide_ddr and top != 'ddr_sim':
        raise ValueError('--wide-ddr requires ddr_sim')
    module = DdrSim(data_width=64) if wide_ddr else TOPS[top]()
    ports = set()
    for name, signal in vars(module).items():
        if isinstance(signal, Signal) and not name.startswith('_'):
            signal.name_override = name
            ports.add(signal)
    if top in ('management', 'virtio_card', 'board_card', 'ddr_sim'):
        for name, _, _ in module.bus.layout:
            signal = getattr(module.bus, name)
            signal.name_override = 'mgmt_' + name
            ports.add(signal)
    if top not in ('dma_window', 'ddr_layout', 'frame_check', 'file_header', 'file_error', 'queue_beat',
                   'block_span', 'file_span', 'block_plan'):
        module.cd_sys = ClockDomain('sys', reset_less=True)
        module.cd_sys.clk.name_override = 'clk'
        ports.add(module.cd_sys.clk)
    if top in ('virtio_card', 'board_card', 'ddr_sim'):
        module.cd_pcie = ClockDomain('pcie', reset_less=True)
        ports.add(module.cd_pcie.clk)
    if top in ('virtio_card', 'board_card', 'ddr_sim', 'mac_bridge'):
        for prefix in (('',) if top == 'mac_bridge' else ('net_', 'file_')):
            for direction in ('tx', 'rx'):
                domain = prefix + direction
                cd = ClockDomain(domain, reset_less=True)
                setattr(module, 'cd_' + domain, cd)
                ports.add(cd.clk)
    rtl = verilog.convert(module, ios=ports, name='tidefs_' + top, regs_init=False)
    path.write_text(rtl.main_source)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('top', choices=TOPS)
    parser.add_argument('output', type=Path)
    parser.add_argument('--wide-ddr', action='store_true', help='use a 512-bit controller in ddr_sim')
    args = parser.parse_args()
    if args.wide_ddr and args.top != 'ddr_sim':
        parser.error('--wide-ddr requires ddr_sim')
    build(args.top, args.output, args.wide_ddr)
