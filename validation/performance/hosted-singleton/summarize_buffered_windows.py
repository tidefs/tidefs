#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check request coverage and summarize the untraced read-ahead pairs."""

import argparse
import json
from pathlib import Path
from statistics import median


def summarize(path):
    pairs, traces = {}, set()
    for line in path.read_text().splitlines():
        row = json.loads(line)
        assert row['size'] == 64 << 20 and len(row['passes']) == 2
        assert row['sha256'] == '9d6197fdb0a4b645b01df20249224c9e58909289c010b7cbe5d0f1a7e8f0365f'
        assert not row['digest_phases'] and not row['trace']
        kind = 'zfs' if row['arm'] == 'zfs' else row['set_readahead_kib'] or 128
        if row['fuse_trace']:
            assert row['round'] == 0 and kind in (128, 512, 1024) and kind not in traces
            assert row['default_readahead_kib'] == 128 and row['fuse_init']['readahead'] == 128 << 10
            count = 64 * 1024 // kind
            for run in row['passes']:
                assert run['sizes'] == [[kind * 1024, count]] and run['requests'] == count
                assert 'MiB_s' not in run
            traces.add(kind)
        else:
            k = row['round'], kind
            assert k not in pairs and all(r['MiB_s'] > 0 and r['p95_ms'] > 0 for r in row['passes'])
            if kind in (512, 1024):
                assert row['default_readahead_kib'] == 128
            pairs[k] = row['passes']
    rounds, arms = range(1, 9), (128, 512, 1024, 'zfs')
    assert traces == {128, 512, 1024} and pairs.keys() == {(r, arm) for r in rounds for arm in arms}
    for i, label in enumerate(('first', 'repeat')):
        print(label)
        for arm in arms:
            group = [pairs[r, arm][i] for r in rounds]
            for k in ('MiB_s', 'p95_ms'):
                values = [sample[k] for sample in group]
                ratios = [pairs[r, arm][i][k] / pairs[r, 128][i][k] for r in rounds]
                wins = sum(r > 1 if k == 'MiB_s' else r < 1 for r in ratios)
                print(f'  {arm} {k} {median(values):.3f} [{min(values):.3f},{max(values):.3f}] '
                      f'vs 128 {100 * (median(ratios) - 1):+.1f}% ({wins}/8)')
        print('  max coarse steal %', round(max(p[i]['steal_pct'] for p in pairs.values()), 2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('rows', type=Path)
    summarize(parser.parse_args().rows)
