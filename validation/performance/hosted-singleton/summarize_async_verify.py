#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the six-round inline, asynchronous, and OpenZFS read bracket."""

import argparse
import json
from pathlib import Path
from statistics import median

ARMS = ('inline', 'async', 'zfs')
CLIENTS = (1, 2, 4)
ROUNDS = range(1, 7)


def summarize(path):
    rows = {}
    for line in path.read_text().splitlines():
        row = json.loads(line)
        trial, arm, n, pre = (row[k] for k in ('round', 'arm', 'clients', 'preopen'))
        key = trial, arm, n, pre
        assert key not in rows, key
        rows[key] = row
        assert row['trace'] == (trial == 0) and not row['phases'] and not row['hold_owner']
        assert row['verified_bytes'] == 16 << 20
        assert row['data_sha256'] == '77c5cb04419a42275ff9c0eca3eefd3a66617ae4645dcbdae10f5662c4ad3835'
        sample = row['first_read']
        assert sample['exact_reads'] + sample['eagain_reads'] == 16
        if arm == 'zfs':
            assert row['mode'] == 'zfs' and trial and row['verifier_workers'] == 0
            assert row['zfs_dio'] == {'direct_read_count': 16, 'direct_read_bytes': 2 << 20}
        else:
            width = max(n, 2)
            assert row['workers'] == row['read_slots'] == width
            assert row['verifier_workers'] == (width if arm == 'async' else 0)
            assert row['mode'] == 'hosted-unit' and row['mapped'] and row['published_views']
            assert row['witnesses'] == 16
        if trial:
            assert sample['operations'] == 16
            assert (sample['MiB_s'] is not None) == (sample['exact_reads'] == 16)
        else:
            assert 'MiB_s' not in sample and 'p95_ms' not in sample
            assert row['worker_requests'] == dict(unit=row['worker_frames'], strict=0, manifest=0)
            assert row['published_route_exact'] == (row['worker_frames'] == sample['exact_reads'] == 16)
            print('route', arm, n, pre, sample['exact_reads'], row['worker_frames'])
        if sample['eagain_reads']:
            print('incomplete batch', *key, 'exact', sample['exact_reads'], 'EAGAIN', sample['eagain_reads'])
    expected = {(r, arm, n, pre) for n in CLIENTS for pre in (False, True)
                for arm in ARMS for r in (ROUNDS if arm == 'zfs' else range(7))}
    assert rows.keys() == expected, (expected - rows.keys(), rows.keys() - expected)

    def metric(r, arm, n, pre):
        sample = rows[r, arm, n, pre]['first_read']
        if sample['MiB_s'] is not None:
            return sample['MiB_s'], sample['p95_ms']['file']
        return None

    print('preopen clients arm exact median_MiB_s low_MiB_s high_MiB_s median_p95_ms')
    for pre in (False, True):
        for n in CLIENTS:
            for arm in ARMS:
                group = [v for r in ROUNDS if (v := metric(r, arm, n, pre)) is not None]
                if not group:
                    print(pre, n, arm, '0/6 no complete samples')
                    continue
                speeds, tails = zip(*group)
                print(pre, n, arm, f'{len(group)}/6', *(f'{x:.1f}' for x in (median(speeds), min(speeds), max(speeds))),
                      f'{median(tails):.3f}')
    print('preopen clients denominator pairs median_paired_throughput_pct wins median_paired_p95_pct wins')
    for pre in (False, True):
        for n in CLIENTS:
            for against in ('inline', 'zfs'):
                pairs = [(a, b) for r in ROUNDS if (a := metric(r, 'async', n, pre)) is not None
                         and (b := metric(r, against, n, pre)) is not None]
                if not pairs:
                    print(pre, n, against, 'no complete pairs')
                    continue
                speed, tail = zip(*[(a[0] / b[0], a[1] / b[1]) for a, b in pairs])
                print(pre, n, against, len(pairs), f'{100 * (median(speed) - 1):+.1f}', sum(r > 1 for r in speed),
                      f'{100 * (median(tail) - 1):+.1f}', sum(r < 1 for r in tail))
    print('steal max (coarse guest ticks)', max(row['first_read'].get('steal_pct', 0) for row in rows.values()))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('rows', type=Path)
    summarize(parser.parse_args().rows)
