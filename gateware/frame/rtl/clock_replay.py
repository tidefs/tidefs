# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a HashClockTrace transcript against every sampled RTL Exchange offer."""
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from build import build

HERE = Path(__file__).resolve().parent


def run(trace):
    m = re.fullmatch(r'\s*= "((?:[0-9]+ [0-9]+\n)+)END ([0-9]+)"\s*: string\s*', trace)
    if not m:
        raise ValueError('incomplete clock trace')
    rows = [tuple(map(int, row.split())) for row in m[1].splitlines()]
    final = int(m[2])
    # Reject vacuous model runs: two distinct digests must become visible,
    # one drained by take and one discarded by reset, in that order.
    retired = [(cmd >> 259, out % 2**256) for cmd, out in rows
               if out >> 256 == 1 and (cmd & (9 << 256))]
    if ([reset for reset, _ in retired] != [0, 1]
            or retired[0][1] == retired[1][1] or final != 4 << 256):
        raise ValueError('trace missing expected result handoffs or final idle')
    with tempfile.TemporaryDirectory(prefix='tidefs-hash-clock.') as tmp:
        work = Path(tmp)
        with (work/'edges.mem').open('w', encoding='ascii') as f:
            for cmd, out in rows:
                if cmd >= 2**260 or out >= 2**259:
                    raise ValueError('pin value outside Exchange width')
                print(f'{(cmd << 259) | out:0130x}', file=f)
        build('frame_hash', work/'hash.v')
        subprocess.run(['iverilog', '-g2012', '-Wall', '-s', 'clock_test',
                        f'-Pclock_test.EDGES={len(rows)}', '-o', 'sim', str(HERE/'clock_tb.sv'),
                        'hash.v'],
                       cwd=work, check=True)
        sim = subprocess.run(['vvp', 'sim'], cwd=work, text=True, stdout=subprocess.PIPE)
        if sim.returncode or f'PASSED {len(rows)} clock edges and final idle' not in sim.stdout.splitlines():
            sys.exit(sim.stdout or 'incomplete RTL replay')
        print(sim.stdout, end='')


if __name__ == '__main__':
    run(Path(sys.argv[1]).read_text(encoding='ascii'))
