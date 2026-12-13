# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the RAM lanes and control crossings of the mapped LiteX card."""

from collections import Counter
import json
import sys


def unpack(data, parity):
    # The mapper puts every ninth data bit on a parity pin.
    word = []
    for i, bit in enumerate(parity):
        word.extend(data[8*i:8*i+8])
        word.append(bit)
    return word


def check_banks(card, clocks):
    ports = card['ports']
    macs = {f'{port}_{direction}_clk' for port in ('net', 'file') for direction in ('rx', 'tx')}
    # Each return word goes to 4096-deep slices. Each file queue also
    # has a 128-word final page. The card replay doesn't reach page 33.
    slices = set()
    for port in ('ddr', 'hip_ddr', 'fs_ddr'):
        word = ports[port + '_rdata_data']['bits']
        for width in ([9] if port == 'ddr' else [9, 72]):
            for i in range(0, 256, width):
                slices.add((width, tuple(word[i:i+width])))

    for name, cell in card['cells'].items():
        if not cell['type'].startswith('RAMB'):
            continue
        if cell['type'] != 'RAMB36E1':
            raise ValueError(f'{name}: unexpected block RAM type')
        pins = cell['connections']
        params = cell['parameters']
        a, b = clocks[pins['CLKARDCLK'][0]], clocks[pins['CLKBWRCLK'][0]]
        widths = tuple(int(params[k], 2) for k in ('READ_WIDTH_A', 'WRITE_WIDTH_A',
                                                    'READ_WIDTH_B', 'WRITE_WIDTH_B'))
        if params['RAM_MODE'] == 'TDP' and widths == (0, 9, 9, 0):
            data = unpack(pins['DIADI'][:8], pins['DIPADIP'][:1])
        elif params['RAM_MODE'] == 'SDP' and widths == (72, 0, 0, 72):
            data = unpack(pins['DIADI'] + pins['DIBDI'], pins['DIPADIP'] + pins['DIPBDIP'])
        else:
            raise ValueError(f'{name}: unexpected block RAM configuration')

        if a == b == 'clk':
            # Ignore only unused high pins of the last slice.
            width = len(data)
            while data and data[-1] == 'x':
                data.pop()
            key = width, tuple(data)
            if key not in slices:
                raise ValueError(f'{name}: missing, duplicated or reordered DDR data bits')
            slices.remove(key)
            continue

        # In simple dual-port mode A reads and B writes. Check the MAC
        # side against its port and require independent bits on the other.
        remote = b if a == 'clk' else a
        if remote not in macs or len(data) != 72:
            raise ValueError(f'{name}: unexpected MAC RAM clock or width')
        macs.remove(remote)
        prefix = remote[:-3]
        if (a, b) != (('clk', remote) if prefix.endswith('rx_') else (remote, 'clk')):
            raise ValueError(f'{name}: wrong clock direction')
        result = unpack(pins['DOADO'] + pins['DOBDO'], pins['DOPADOP'] + pins['DOPBDOP'])
        for bits in (data[:65], result[:65]):
            if len({bit for bit in bits if isinstance(bit, int)}) != 65:
                raise ValueError(f'{name}: MAC frame bits share a pin or use a constant')
        external = data if a == 'clk' else result
        if external[:65] != ports[prefix + 'data']['bits'] + ports[prefix + 'last']['bits']:
            raise ValueError(f'{name}: wrong MAC payload or end-of-frame pin')
    if macs or slices:
        raise ValueError(f'missing MAC clocks {macs} or DDR slices ({len(slices)})')
    print('Checked both MACs, three DDR return banks and two file overflow pages')


def check_crossings(card, clocks):
    signals = {wire: name for name, net in card['netnames'].items()
               if net['attributes'].get('ASYNC_REG') == 'TRUE' for wire in net['bits']}
    ports = card['ports']
    sinks = Counter(wire for port in ports.values() if port['direction'] == 'output' for wire in port['bits'])
    flops = {}
    for cell in card['cells'].values():
        pins = cell['connections']
        if cell['type'] in ('FDRE', 'FDSE'):
            flops[pins['Q'][0]] = pins
        for name, bits in pins.items():
            if cell['port_directions'][name] == 'input':
                sinks.update(bits)

    chains = Counter()
    paired = Counter()
    for second, name in signals.items():
        if second not in flops:
            raise ValueError(f'{name}: marked bit is not a flip-flop')
        stage = flops[second]
        first = stage['D'][0]
        if first not in signals:
            continue
        # No logic between stages. Only the second stage may observe the first.
        if sinks[first] != 1:
            raise ValueError(f'{name}: first-stage fanout is {sinks[first]}')
        dest = clocks[stage['C'][0]]
        reset = 'cold_reset' if dest == 'clk' else dest[:-3] + 'reset'
        for wire in (first, second):
            pins = flops[wire]
            if pins['C'] != stage['C'] or pins.get('R') != ports[reset]['bits'] or pins['CE'] != ['1']:
                raise ValueError(f'{name}: wrong clock, reset or enable')
            paired[wire] += 1
        source = flops[flops[first]['D'][0]]
        chains[clocks[source['C'][0]], dest] += 1

    # PCIe: BAR and three DMA slots, plus FLR, IRQ and quarantine levels.
    # Each MAC has one TX slot and two RX slots, with a toggle each way.
    expected = Counter()
    for remote, slots in [('pcie_clk', 8), ('net_tx_clk', 1), ('net_rx_clk', 2),
                          ('file_tx_clk', 1), ('file_rx_clk', 2)]:
        expected['clk', remote] = expected[remote, 'clk'] = slots
    if paired != Counter(signals.keys()) or chains != expected:
        raise ValueError(f'unpaired stages or unexpected crossings: {chains}')
    print(f'Checked {chains.total()} mapped two-stage synchronizers')


if __name__ == '__main__':
    with open(sys.argv[1]) as design:
        card = json.load(design)['modules']['tidefs_virtio_card']
    clocks = {port['bits'][0]: name for name, port in card['ports'].items() if name.endswith('clk')}
    check_banks(card, clocks)
    check_crossings(card, clocks)
