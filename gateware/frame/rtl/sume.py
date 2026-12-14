#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Elaborate TideFS on rev. C NetFPGA-SUME with an external I/O shell."""

import argparse
from pathlib import Path
from shutil import copyfile

from litedram.gen import LiteDRAMCoreControl
from litedram.modules import MT8KTF51264
from litedram.phy.s7ddrphy import V7DDRPHY
from litex.build.generic_platform import IOStandard, Misc, Pins
from litex.gen import LiteXModule
from litex.soc.cores.clock import S7IDELAYCTRL, S7PLL
from litex.soc.integration.builder import Builder
from litex.soc.integration.soc_core import SoCCore
from litex.soc.interconnect.csr import CSRStatus, CSRStorage
from litex_boards.platforms.digilent_netfpga_sume import Platform
from migen import ClockDomain, If, Instance, Mux, ResetSignal, Signal

from board import BoardCard

SYS = 100_000_000
MGMT = 0x20000000
REGION = 511
CPU_RAM = 16 << 20

# FPGA-side direction in Corundum's rev. C reference constraints
# (corundum/corundum@1ca0151b9, fpga/mqnic/NetFPGA_SUME/fpga/fpga.xdc).
# The upstream LiteX-Boards SFP names describe the opposite direction.
IO = [
    ('pcie_rx_p', 'i', Pins('Y4 AA6 AB4 AC6 AD4 AE6 AF4 AG6')),
    ('pcie_rx_n', 'i', Pins('Y3 AA5 AB3 AC5 AD3 AE5 AF3 AG5')),
    ('pcie_tx_p', 'o', Pins('W2 AA2 AC2 AE2 AG2 AH4 AJ2 AK4')),
    ('pcie_tx_n', 'o', Pins('W1 AA1 AC1 AE1 AG1 AH3 AJ1 AK3')),
    ('pcie_refclk_p', 'i', Pins('AB8')),
    ('pcie_refclk_n', 'i', Pins('AB7')),
    ('pcie_perst_n', 'i', Pins('AY35'), IOStandard('LVCMOS18'), Misc('PULLUP TRUE')),
    ('sfp_rx_p', 'i', Pins('A6 B8')),
    ('sfp_rx_n', 'i', Pins('A5 B7')),
    ('sfp_tx_p', 'o', Pins('B4 C2')),
    ('sfp_tx_n', 'o', Pins('B3 C1')),
    ('sfp_refclk_p', 'i', Pins('E10')),
    ('sfp_refclk_n', 'i', Pins('E9')),
    ('sfp_los', 'i', Pins('L17 L20'), IOStandard('LVCMOS15')),
    ('sfp_tx_disable', 'o', Pins('M18 B31'), IOStandard('LVCMOS15')),
    ('sfp_clk_reset', 'o', Pins('BA29'), IOStandard('LVCMOS18')),
    ('i2c_scl', 'io', Pins('AK24'), IOStandard('LVCMOS18'), Misc('PULLUP TRUE')),
    ('i2c_sda', 'io', Pins('AK25'), IOStandard('LVCMOS18'), Misc('PULLUP TRUE')),
    ('i2c_mux_reset', 'o', Pins('AM39'), IOStandard('LVCMOS15')),
]


class Clocking(LiteXModule):
    def __init__(self, platform):
        self.cd_sys = ClockDomain('sys')
        self.cd_sys4x = ClockDomain('sys4x')
        self.cd_idelay = ClockDomain('idelay')
        self.pll = pll = S7PLL(speedgrade=-3)
        pll.register_clkin(platform.request('clk200'), 200_000_000)
        self.comb += pll.reset.eq(platform.request('cpu_reset_n'))
        pll.create_clkout(self.cd_sys, SYS)
        pll.create_clkout(self.cd_sys4x, 4 * SYS)
        pll.create_clkout(self.cd_idelay, 200_000_000)
        self.idelayctrl = S7IDELAYCTRL(self.cd_idelay)


class ManagerPort(LiteXModule):
    """One trusted MMIO command slot, preserving Wishbone ERR for firmware."""

    def __init__(self, bus):
        self.enable = CSRStorage(2, name='enable', description='Block and file link permissions')
        self.data = CSRStorage(32, name='data')
        self.command = CSRStorage(8, name='command')
        self.status = CSRStatus(2, name='status')  # 0 idle/busy, 1 ACK, 2 ERR, 3 uncertain
        self.reply = CSRStatus(32, name='reply')
        active, write = Signal(), Signal()
        word, payload, elapsed = Signal(7), Signal(32), Signal(3)
        result = Signal(2)
        self.comb += [bus.cyc.eq(active), bus.stb.eq(active), bus.sel.eq(15),
                      bus.adr.eq((MGMT >> 2) | word), bus.we.eq(write), bus.dat_w.eq(payload),
                      self.status.status.eq(Mux(self.command.re, 0, result))]
        self.sync += If(active,
            If(bus.ack | bus.err | (elapsed == 7),
                active.eq(0),
                If(bus.ack & ~bus.err, result.eq(1), self.reply.status.eq(bus.dat_r)
                ).Elif(bus.err & ~bus.ack, result.eq(2)
                ).Else(result.eq(3)),
            ).Else(elapsed.eq(elapsed + 1)),
        ).Elif(self.command.re,
            active.eq(1), word.eq(self.command.storage[:7]), write.eq(self.command.storage[7]),
            payload.eq(self.data.storage), elapsed.eq(0),
            result.eq(0), self.reply.status.eq(0),
        )


class Sume(SoCCore):
    def __init__(self):
        platform = Platform()
        platform.add_extension([(name, 0, *pins) for name, _, *pins in IO])
        self.crg = Clocking(platform)
        super().__init__(platform, SYS, ident='TideFS NetFPGA-SUME', cpu_type='vexriscv',
                         integrated_rom_size=0x20000, integrated_sram_size=0x8000,
                         with_ctrl=False, with_jtagbone=True)
        self.ddrphy = V7DDRPHY(platform.request('ddram', 0), memtype='DDR3', nphases=4,
                               sys_clk_freq=SYS)
        self.add_sdram('sdram', phy=self.ddrphy, module=MT8KTF51264(SYS, '1:4'), size=CPU_RAM,
                       l2_cache_size=0)
        self.ddrctrl = LiteDRAMCoreControl()
        self.tidefs = card = BoardCard(MGMT, REGION)
        self.tidefs_mgmt = ManagerPort(card.bus)
        card.connect_ddr(self.sdram.crossbar)
        self.comb += [card.cold_reset.eq(ResetSignal()),
                      card.ddr_admitted.eq(self.ddrctrl.init_done.storage & ~self.ddrctrl.init_error.storage)]
        self.add_config('TIDEFS_DDR_REGION', REGION)

        self.io_ports = ports = {(direction, name): platform.request(name) for name, direction, *_ in IO}
        ports['i', 'sys_clk'] = self.crg.cd_sys.clk
        ports['i', 'cold_reset'] = card.cold_reset
        ports['o', 'pcie_reset'] = card.pcie_reset
        # First probe is permitted only after tidefs_boot authorizes both
        # devices. Don't withdraw that permission on one owner's handback.
        ready = Signal()
        self.sync += If(card.ddr_admitted & card.net_owner.bound & card.file_owner.bound &
                        (self.tidefs_mgmt.enable.storage == 3), ready.eq(1))
        ports['i', 'admission_complete'] = ready
        for name, freq in [('pcie', 125_000_000), *((f'{p}_{d}', 156_250_000)
                           for p in ('net', 'file') for d in ('tx', 'rx'))]:
            domain = ClockDomain(name, reset_less=True)
            setattr(self, 'cd_' + name, domain)
            ports['o', name + '_clk'] = domain.clk
            platform.add_period_constraint(domain.clk, 1e9 / freq)
        for direction, fields in (
                ('i', 'bar_ready bar_result bar_reply_valid dma_valid dma_write dma_address dma_be '
                      'dma_data dma_function dma_tag blk_reset_done fs_reset_done blk_irq fs_irq '
                      'blk_quarantine fs_quarantine'),
                ('o', 'bar_valid bar_function bar_write bar_address bar_enable bar_data bar_reply_ready '
                      'dma_ready cpl_valid cpl_function cpl_tag cpl_failed cpl_data blk_flr fs_flr')):
            for field in fields.split():
                ports[direction, field] = getattr(card, field)
        for i, link in enumerate(('net', 'file')):
            for direction, fields in (
                    ('i', 'tx_valid tx_last tx_keep tx_data rx_drop'),
                    ('o', 'tx_reset tx_ready rx_reset rx_valid rx_last rx_good rx_keep rx_data')):
                for field in fields.split():
                    name = f'{link}_{field}'
                    ports[direction, name] = getattr(card, name)
            actual = Signal()
            ports['o', f'{link}_link_ok'] = actual
            self.comb += getattr(card, link + '_online').eq(actual & self.tidefs_mgmt.enable.storage[i])
        self.specials += Instance('tidefs_sume_io', **{f'{d}_{n}': s for (d, n), s in ports.items()})

    def declaration(self):
        # Never add this contract file to the build as a substitute for IP.
        kind = {'i': 'input', 'o': 'output', 'io': 'inout'}
        items = [f'    {kind[d]} wire ' + (f'[{len(s)-1}:0] ' if len(s) > 1 else '') + n
                 for (d, n), s in self.io_ports.items()]
        return '// Interface only. Supply a real implementation.\nmodule tidefs_sume_io (\n' + ',\n'.join(items) + '\n);\n'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--io-source', action='append', type=Path, default=[], help='external shell RTL or XCI')
    parser.add_argument('--timing-xdc', type=Path, help='external shell and card CDC timing constraints')
    parser.add_argument('--bios', action='store_true', help='compile and embed the LiteX BIOS')
    parser.add_argument('--build', action='store_true', help='run Vivado with actual I/O sources and BIOS')
    args = parser.parse_args()
    if args.build and not (args.bios and args.io_source and args.timing_xdc):
        parser.error('--build needs --bios, --io-source and --timing-xdc')
    for path in [*args.io_source, *([args.timing_xdc] if args.timing_xdc else [])]:
        if not path.is_file() or path.stat().st_size == 0:
            parser.error(f'missing or empty input: {path}')
    soc = Sume()
    for source in args.io_source:
        if source.suffix == '.xci':
            soc.platform.add_ip(str(source.resolve()))
        else:
            soc.platform.add_source(str(source.resolve()))
    out = args.output.resolve()
    if args.timing_xdc:
        out.mkdir(parents=True, exist_ok=True)
        constraints = out / 'tidefs_sume_external.xdc'
        if args.timing_xdc.resolve() != constraints:
            copyfile(args.timing_xdc, constraints)
        soc.platform.toolchain.pre_optimize_commands.append('read_xdc ../tidefs_sume_external.xdc')
    Builder(soc, output_dir=str(out), csr_csv=str(out / 'csr.csv'),
            compile_software=args.bios, compile_gateware=args.build).build(build_name='tidefs_sume')
    (out / 'tidefs_sume_io.ports').write_text(soc.declaration())


if __name__ == '__main__':
    main()
