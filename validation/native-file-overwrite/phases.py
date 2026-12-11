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
    p.add_argument('--graph', action='store_true', help='also validate the three graph inspections')
    opts = p.parse_args()
    root = opts.consoles
    for arm in ('tidefs', 'prefix'):
        if opts.graph:
            graph_report(root, arm)
        runs = []
        for rep in range(1, 4):
            totals = collect(root / f'{rep}-profile-{arm}' / 'write.console')
            row = {key: value if key in ('reads', 'puts') else round(value / 1e6, 3)
                   for key, value in totals.items()}
            print(f'{rep} {arm}: {row}', flush=True)
            runs.append(row)
        print(f'{arm} medians: { {key: median(r[key] for r in runs) for key in runs[0]} }')


def graph_totals(console):
    s = console.read_text(errors='replace')
    rows = [tuple(map(int, row)) for row in re.findall(
        r'NFW:graph ' + ' '.join([r'(\d+)'] * 8) + r'\s*$', s, re.M)]
    if len(rows) != 4 * 108 or s.count('NFW:graph ') != len(rows):
        raise ValueError(f'expected four graph rows per edit: {console} ({len(rows)})')
    names = ('outside', 'predecessor', 'predicted', 'fresh')
    columns = ('wall', 'reads', 'read', 'inputs', 'memo', 'misses', 'digest', 'residual')
    sums = [[0] * len(columns) for _ in names]
    for i, (stage, wall, reads, read, inputs, memo, misses, digest) in enumerate(rows):
        residual = wall - read - memo if stage else 0
        if stage != i % 4 or reads < 1 or inputs < 1 or not 0 <= misses <= inputs or digest > memo:
            raise ValueError(f'invalid stage counts {rows[i]}: {console}')
        if (stage and residual < 0) or (not stage and wall):
            raise ValueError(f'inconsistent stage spans {rows[i]}: {console}')
        if i >= 4 * 12:
            for k, value in enumerate((wall, reads, read, inputs, memo, misses, digest, residual)):
                sums[stage][k] += value
    total = collect(console)
    if sum(row[1] for row in sums) != total['reads'] or sum(row[2] for row in sums) != total['read']:
        raise ValueError(f'graph reads do not account for worker reads: {console}')
    if sum(row[0] for row in sums) + total['data'] + total['backup'] + total['primary'] > total['worker']:
        raise ValueError(f'graph time and syncs exceed worker: {console}')
    return {name: dict(zip(columns, row, strict=True)) for name, row in zip(names, sums, strict=True)}


def graph_report(root, arm):
    runs = [graph_totals(root / f'{rep}-profile-{arm}' / 'write.console') for rep in range(1, 4)]
    for rep, run in enumerate(runs, 1):
        print(f'{rep} {arm} graph: {run}')
    counts = ('reads', 'inputs', 'misses')
    for stage in runs[0]:
        stats = {k: (median(run[stage][k] for run in runs) if k in counts else
                     round(median(run[stage][k] for run in runs) / 1e6, 3)) for k in runs[0][stage]}
        print(f'{arm} graph {stage} medians (counts / ms): {stats}')


if __name__ == '__main__':
    main()
