#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check every instrumented overwrite and account for time within the same batch."""
import argparse
from pathlib import Path
import re
from statistics import median


def collect(console):
    s = console.read_text(errors='replace')
    pattern = r'NFW:profile ' + ' '.join([r'(\d+)'] * 12) + r'\s*$'
    rows = [tuple(map(int, row)) for row in re.findall(pattern, s, re.M)]
    if len(rows) != 108 or s.count('NFW:profile ') != len(rows):
        raise ValueError(f'expected 108 stable write rows: {console} ({len(rows)})')
    elapsed, = map(int, re.findall(r'NFW:elapsed-ns=(\d+)\b', s))
    times = {key: 0 for key in ('queue', 'worker', 'cpu', 'wake', 'reads', 'read', 'puts',
                                'put', 'data', 'backup', 'primary', 'other-worker')}
    for q, wall, cpu, wake, reads, read, puts, put, syncs, data, backup, primary in rows[12:]:
        if syncs != 3 or puts != 7 or not reads or not min(data, backup, primary, read, put):
            raise ValueError(f'unexpected I/O path: {console}')
        other = wall - data - backup - primary - put - read
        if min(other, wall - cpu) < 0:
            raise ValueError(f'inconsistent worker timing: {console}')
        for key, value in zip(times, (q, wall, cpu, wake, reads, read, puts, put,
                                      data, backup, primary, other), strict=True):
            times[key] += value
    times['outside'] = elapsed - times['queue'] - times['worker'] - times['wake']
    if times['outside'] < 0:
        raise ValueError(f'worker window exceeds batch: {console}')
    return dict(elapsed=elapsed, **times)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('consoles', type=Path)
    root = p.parse_args().consoles
    for arm in ('tidefs', 'prefix'):
        runs = []
        for rep in range(1, 4):
            totals = collect(root / f'{rep}-profile-{arm}' / 'write.console')
            row = {key: value if key in ('reads', 'puts') else round(value / 1e6, 3)
                   for key, value in totals.items()}
            print(f'{rep} {arm}: {row}', flush=True)
            runs.append(row)
        print(f'{arm} medians: { {key: median(r[key] for r in runs) for key in runs[0]} }')


if __name__ == '__main__':
    main()
