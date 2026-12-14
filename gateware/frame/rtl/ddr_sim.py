# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Simulation only. Use the same external LiteDRAM interfaces as a board."""

from litedram.core import ControllerSettings, LiteDRAMController, LiteDRAMCrossbar
from litedram.modules import MT41K128M16
from litedram.phy.model import SDRAMPHYModel
from litex.gen import LiteXModule
from migen import ResetInserter, Signal

from virtio import VirtioCard


class _Ddr3(LiteXModule):
    def __init__(self, data_width):
        # One rank of x16 parts. The system clock is one fourth of CK.
        freq = 100_000_000
        part = MT41K128M16(freq, '1:4', speedgrade='800')
        self.phy = phy = SDRAMPHYModel(part, data_width=data_width, clk_freq=freq)
        self.controller = ctrl = LiteDRAMController(
            phy.settings, part.geom_settings, part.timing_settings, freq,
            controller_settings=ControllerSettings())
        self.comb += ctrl.dfi.connect(phy.dfi)
        self.crossbar = LiteDRAMCrossbar(ctrl.interface)


class DdrSim(VirtioCard):
    def __init__(self, data_width=32):
        super().__init__()
        self.memory = ResetInserter()(_Ddr3(data_width))
        # Function reset must not clear bank locks or delayed data events.
        self.comb += self.memory.reset.eq(self.cold_reset)
        crossbar = self.memory.crossbar
        self.connect_ddr(crossbar)
        # Observe the shared controller side. The three width-converted
        # user ports have their own buffers, not a shared ready signal.
        ports = crossbar.masters
        self.ddr_bad_write, self.ddr_bad_read = Signal(), Signal()
        self.comb += [
            self.ddr_bad_write.eq((sum(p.wdata.ready for p in ports) > 1) |
                                  (sum(p.wdata.ready & ~p.wdata.valid for p in ports) != 0)),
            self.ddr_bad_read.eq((sum(p.rdata.valid for p in ports) > 1) |
                                 (sum(p.rdata.valid & ~p.rdata.ready for p in ports) != 0)),
        ]
