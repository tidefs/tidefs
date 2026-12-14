#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the NetFPGA-SUME control slot through a real LiteX CSR bank."""

import argparse
import csv
from pathlib import Path
import re

from litex.gen import LiteXModule
from litex.soc.interconnect import csr_bus, wishbone
from migen.sim import run_simulation

from sume import MGMT, ManagerPort


class Test(LiteXModule):
    def __init__(self):
        self.wb = wishbone.Interface(data_width=32, adr_width=30, addressing='word')
        self.csr = csr_bus.Interface(data_width=32)
        self.port = ManagerPort(self.wb)
        self.bank = csr_bus.CSRBank(self.port.get_csrs(), bus=self.csr)


def check(dut):
    bus, wb = dut.csr, dut.wb

    def read(address):
        # CSRBank registers its read output. Sample after both the
        # address change and the registered response have settled.
        yield bus.adr.eq(address)
        yield bus.re.eq(1)
        yield
        yield
        result = yield bus.dat_r
        yield bus.re.eq(0)
        return result

    def issue(word, write, data, result):
        yield from bus.write(1, data)
        yield from bus.write(2, word | (128 if write else 0))
        for _ in range(5):
            if (yield wb.cyc):
                break
            yield
        else:
            raise AssertionError('missing Wishbone command')
        assert (yield wb.adr) == (MGMT >> 2) + word
        assert (yield wb.we) == write and (yield wb.sel) == 15
        assert (yield wb.dat_w) == data
        # The command must remain latched, even if the CSR payload changes.
        yield from bus.write(1, ~data & 0xffffffff)
        assert (yield wb.cyc) and (yield wb.dat_w) == data
        yield wb.dat_r.eq(0x70ba0bde)
        yield wb.ack.eq(result == 1)
        yield wb.err.eq(result == 2)
        for _ in range(12):
            got = yield from read(3)
            if got:
                break
            yield
        assert got == result and not (yield wb.cyc) and not (yield wb.stb)
        yield wb.ack.eq(0)
        yield wb.err.eq(0)
        assert (yield from read(4)) == (0x70ba0bde if result == 1 else 0)
        yield

    assert not (yield dut.port.enable.storage) and not (yield wb.cyc)
    yield from issue(31, False, 0, 1)
    yield from issue(46, True, 0x12345678, 2)
    yield from issue(32, True, 0xffeeddcc, 3)
    yield from issue(62, False, 0, 1)
    yield from bus.write(0, 2)
    yield
    assert (yield dut.port.enable.storage) == 2


def check_build(out):
    with (out / 'csr.csv').open() as stream:
        rows = [row for row in csv.reader(stream) if len(row) == 5]
    memories = {name: (int(start, 0), int(size))
                for kind, name, start, size, _ in rows if kind == 'memory_region'}
    assert memories['main_ram'] == (0x40000000, 16 << 20), 'CPU map overlaps reserved staging'
    registers = {name: mode for kind, name, _, _, mode in rows if kind == 'csr_register'}
    for name in ('ddrctrl_init_done', 'ddrctrl_init_error', 'tidefs_mgmt_enable',
                 'tidefs_mgmt_command', 'tidefs_mgmt_data'):
        assert registers[name] == 'rw', name
    for name in ('tidefs_mgmt_status', 'tidefs_mgmt_reply'):
        assert registers[name] == 'ro', name
    top = (out / 'gateware' / 'tidefs_sume.v').read_text()
    xdc = (out / 'gateware' / 'tidefs_sume.xdc').read_text()
    physical = dict(re.findall(r'set_property LOC (\w+) \[get_ports \{([^}]+)\}\]', xdc))
    assert len(physical) == len(re.findall(r'set_property LOC ', xdc)), 'shared physical pin'
    for pin, port in (('A6', 'sfp_rx_p[0]'), ('B4', 'sfp_tx_p[0]'), ('B8', 'sfp_rx_p[1]'),
                      ('C2', 'sfp_tx_p[1]'), ('Y4', 'pcie_rx_p[0]'), ('AK4', 'pcie_tx_p[7]')):
        assert physical[pin] == port, (pin, port)
    for clock in ('pcie_clk', 'net_tx_clk', 'net_rx_clk', 'file_tx_clk', 'file_rx_clk'):
        assert f'create_clock -name {clock} ' in xdc, clock
    instance = top.split('tidefs_sume_io tidefs_sume_io(', 1)[1].split('\n);\n', 1)[0]
    ports = (out / 'tidefs_sume_io.ports').read_text()
    assert set(re.findall(r'^\s*\.(\w+)\s*\(', instance, re.M)) == set(
        re.findall(r'wire (?:\[\d+:0\] )?(\w+)[,\n]', ports))
    print('PASSED generated CPU RAM aperture, CSR map, physical pins and external I/O contract')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path, nargs='?', help='also validate a generated reference build')
    args = parser.parse_args()
    test = Test()
    run_simulation(test, check(test))
    print('PASSED management slot ACK, ERR, timeout and independent link permission')
    if args.output:
        check_build(args.output)
