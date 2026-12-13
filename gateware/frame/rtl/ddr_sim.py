# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Simulation only. Use the same external LiteDRAM interfaces as a board."""

from litedram.core import ControllerSettings, LiteDRAMController, LiteDRAMCrossbar
from litedram.modules import MT41K128M16
from litedram.phy.model import SDRAMPHYModel
from litex.gen import LiteXModule
from migen import ResetInserter

from virtio import VirtioCard


class _Ddr3(LiteXModule):
    def __init__(self):
        # Two x16 parts, one rank. The system clock is one fourth of CK.
        freq = 100_000_000
        part = MT41K128M16(freq, '1:4', speedgrade='800')
        self.phy = phy = SDRAMPHYModel(part, data_width=32, clk_freq=freq)
        self.controller = ctrl = LiteDRAMController(
            phy.settings, part.geom_settings, part.timing_settings, freq,
            controller_settings=ControllerSettings())
        self.comb += ctrl.dfi.connect(phy.dfi)
        self.crossbar = LiteDRAMCrossbar(ctrl.interface)


class DdrSim(VirtioCard):
    def __init__(self):
        super().__init__()
        self.memory = ResetInserter()(_Ddr3())
        # Function reset must not clear bank locks or delayed data events.
        self.comb += self.memory.reset.eq(self.cold_reset)
        self.connect_ddr(self.memory.crossbar)
