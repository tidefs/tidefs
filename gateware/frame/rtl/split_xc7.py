# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split a checked Yosys map between UNISIM memories and compiled logic."""

import json
from pathlib import Path
import sys


def pins(cells, direction):
    return {bit for cell in cells.values() for name, bits in cell['connections'].items()
            if cell['port_directions'][name] == direction for bit in bits if isinstance(bit, int)}


def write(path, name, ports, cells):
    module = dict(ports=ports, cells=cells,
                  netnames={k: dict(bits=v['bits']) for k, v in ports.items()})
    with open(path, 'w') as stream:
        json.dump({'modules': {name: module}}, stream)


def split(path, top):
    with open(path) as design:
        net = json.load(design)['modules'][top]
    memory, logic = {}, {}
    for name, cell in net['cells'].items():
        group = memory if cell['type'].startswith('RAM') else logic
        group[name] = cell
    # Keep direct port-to-RAM and RAM-to-RAM connections local. Each net
    # crossing the cut gets one bit, irrespective of how many cells use it.
    ports = net['ports']
    inputs = pins(memory, 'output')
    outputs = pins(memory, 'input')
    for port in ports.values():
        (inputs if port['direction'] == 'input' else outputs).update(port['bits'])
    source = sorted(pins(logic, 'input') & inputs)
    sink = sorted(pins(logic, 'output') & outputs)
    link = {'sample': dict(direction='input', bits=source), 'drive': dict(direction='output', bits=sink)}
    write('logic.json', 'mapped_logic', link, logic)
    memory['compiled'] = dict(type='mapped_logic', parameters={}, attributes={}, hide_name=0,
                              port_directions={k: v['direction'] for k, v in link.items()},
                              connections={k: v['bits'] for k, v in link.items()})
    write('memory.json', top, ports, memory)
    Path('bridge.sv').write_text(f'''module mapped_logic(input [{len(source)-1}:0] sample,
                    output reg [{len(sink)-1}:0] drive);
  reg [{len(sink)-1}:0] result;
  always @(sample) begin
    $tidefs_eval(sample, result);
    // RAMs must sample the old register outputs on the same clock edge.
    drive <= result;
  end
endmodule
''')


if __name__ == '__main__':
    split(sys.argv[1], sys.argv[2])
