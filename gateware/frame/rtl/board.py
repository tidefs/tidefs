# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Board-side Wishbone address and DDR aperture binding; no endpoint IP."""

from litex.soc.interconnect import wishbone
from migen import Mux, Signal

from virtio import VirtioCard


class BoardCard(VirtioCard):
    """The platform provides DDR admission and a private management master."""

    def __init__(self, mgmt_origin=0x20000000, ddr_region=511):
        if mgmt_origin < 0 or mgmt_origin >= 2**32 or mgmt_origin & 511:
            raise ValueError('management origin must be a 32-bit, 512-byte-aligned address')
        if not 0 <= ddr_region < 512:
            raise ValueError('DDR region is outside the first 512 MiB')
        super().__init__()
        core = self.bus
        self.bus = bus = wishbone.Interface(data_width=32, adr_width=30, addressing='word')
        self.ddr_admitted = Signal()
        access = bus.cyc & bus.stb
        decode = bus.adr[7:] == (mgmt_origin >> 9)
        other_region = bus.we & (bus.adr[:7] == 0) & (bus.dat_w != ddr_region)
        selected = decode & ~other_region & self.ddr_admitted & ~self.cold_reset
        self.comb += [
            core.adr.eq(bus.adr[:7]), core.we.eq(bus.we), core.dat_w.eq(bus.dat_w),
            core.sel.eq(bus.sel), core.cti.eq(bus.cti), core.bte.eq(bus.bte),
            core.cyc.eq(selected & bus.cyc), core.stb.eq(selected & bus.stb),
            bus.ack.eq(selected & core.ack), bus.err.eq(Mux(selected, core.err, access)),
            bus.dat_r.eq(Mux(selected & core.ack, core.dat_r, 0)),
        ]
