#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Elaborate one LiteX module for the verifier testbenches or synthesis."""

import argparse
from pathlib import Path

from litex.gen.fhdl import verilog
from migen import ClockDomain, Signal

from dram import DramControl, DramFrame
from frame import FrameCheck, FrameHash
from join import JoinSlot
from ports import RingCursor, StageReader
from virtqueue import QueueCommit, QueueDma, SplitQueue


TOPS = dict(split_queue=SplitQueue, queue_dma=QueueDma, queue_commit=QueueCommit,
            dram_control=DramControl, dram_frame=DramFrame, join_slot=JoinSlot,
            frame_hash=FrameHash, frame_check=FrameCheck,
            ring_cursor=RingCursor, stage_reader=StageReader)


def build(top, path):
    module = TOPS[top]()
    ports = set()
    for name, signal in vars(module).items():
        if isinstance(signal, Signal) and not name.startswith('_'):
            signal.name_override = name
            ports.add(signal)
    if top != 'frame_check':
        module.cd_sys = ClockDomain('sys', reset_less=True)
        module.cd_sys.clk.name_override = 'clk'
        ports.add(module.cd_sys.clk)
    rtl = verilog.convert(module, ios=ports, name='tidefs_' + top, regs_init=False)
    path.write_text(rtl.main_source)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('top', choices=TOPS)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    build(args.top, args.output)
