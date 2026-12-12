#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Validate verification spans within each exact hosted read completion."""

import argparse
from collections import defaultdict
import json
from math import ceil
from pathlib import Path
from statistics import median


def phases(path, exact_reads, complete, paired_touch):
    owner, worker, verified = {}, {}, {}
    for line in path.read_text().splitlines():
        tag, phase, key, *rest = line.split()
        assert tag == 'QA_DIRECT'
        if phase != 'owner_loop':
            marks = {'depth_owner': owner, 'depth_worker': worker, 'unit_verify': verified}[phase]
            assert key not in marks
            marks[key] = tuple(map(int, rest))
    assert owner.keys() == worker.keys() and len(owner) == exact_reads
    assert {str(row[0]) for row in owner.values()} == verified.keys() and len(verified) == exact_reads
    for token, (id_, entered, wire, connected, sending, sent, collection, checked, recheck, replied) in owner.items():
        received, copying, sealed, terminal, returned = worker[token]
        points = verified[str(id_)]
        if paired_touch:
            start, ready, mapped, receipt, bound, touched_start, hashing, hashed = points
        else:
            start, ready, mapped, receipt, bound, hashing, hashed = points
            touched_start = hashing
        timeline = (entered, wire, connected, sending, sent, collection, start, ready, mapped,
                    receipt, bound, touched_start, hashing, hashed, checked, recheck, replied)
        if not complete:
            continue
        assert timeline == tuple(sorted(timeline)) and entered > 0, (path, id_)
        assert sending <= received <= copying <= sealed <= terminal <= ready and terminal <= returned
        spans = {
            'status_poll': ready - start, 'seal_length_map': mapped - ready,
            'receipt': bound - receipt, 'unit_framing': touched_start - bound,
            'unit_hash': hashed - hashing,
            'other': (start - collection) + (receipt - mapped) + (checked - hashed),
            'total_verify': checked - collection,
        }
        if paired_touch:
            spans['first_touch'] = hashing - touched_start
        yield spans


def main(root, paired_touch):
    values = defaultdict(list)
    seen = set()
    per_batch = {}
    for line in (root / 'rows.jsonl').read_text().splitlines():
        row = json.loads(line)
        n, p, r = (row[k] for k in ('clients', 'preopen', 'round'))
        touch = row['touch'] if paired_touch else 0
        assert n in (2, 4) and row['workers'] == row['read_slots'] == n
        assert row['mode'] == 'hosted-unit' and row['mapped'] and row['published_views']
        assert row['phases'] and not row['trace'] and not row['hold_owner']
        exact, refused = (row['first_read'][k] for k in ('exact_reads', 'eagain_reads'))
        assert 0 <= exact <= 16 and exact + refused == 16, row
        assert row['verified_bytes'] == (16 << 20) and row['witnesses'] == 16
        assert row['data_sha256'] == '77c5cb04419a42275ff9c0eca3eefd3a66617ae4645dcbdae10f5662c4ad3835'
        assert (n, p, r, touch) not in seen
        seen.add((n, p, r, touch))
        suffix = f'-t{touch}' if paired_touch else ''
        observed = list(phases(root / f'c{n}-p{int(p)}-r{r}{suffix}.phases', exact,
                               complete=not refused, paired_touch=paired_touch))
        if refused:
            group = (n, p, r, touch) if paired_touch else (n, p, r)
            print('incomplete batch', *group, 'exact with matching spans', exact, 'EAGAIN', refused)
            continue
        if paired_touch:
            per_batch[n, p, r, touch] = {k: median(s[k] for s in observed) / 1000
                                         for k in ('total_verify', 'unit_hash')}
        for spans in observed:
            assert sum(v for k, v in spans.items() if k != 'total_verify') == spans['total_verify']
            for k, v in spans.items():
                values[n, p, touch, k].append(v / 1000)
    assert seen == {(n, p, r, t) for n in (2, 4) for p in (False, True)
                    for r in range(1, 7) for t in ((0, 1) if paired_touch else (0,))}
    print('clients preopen' + (' touch' if paired_touch else '') + ' stage complete_reads mean_us median_us p95_us')
    for (n, p, touch, k), points in sorted(values.items()):
        assert points and len(points) % 16 == 0
        group = (n, p, touch) if paired_touch else (n, p)
        print(*group, k, len(points), f'{sum(points)/len(points):.1f}', f'{median(points):.1f}',
              f'{sorted(points)[ceil(.95 * len(points)) - 1]:.1f}')

    if not paired_touch:
        return
    print('paired median delta (touch minus lazy), per-round medians in us')
    for n in (2, 4):
        for p in (False, True):
            pairs = [(per_batch[n, p, r, 0], per_batch[n, p, r, 1]) for r in range(1, 7)
                     if (n, p, r, 0) in per_batch and (n, p, r, 1) in per_batch]
            assert pairs
            print(n, p, len(pairs), {k: round(median(b[k] - a[k] for a, b in pairs), 1)
                                     for k in ('total_verify', 'unit_hash')})


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('evidence', type=Path)
    parser.add_argument('--paired-touch', action='store_true')
    args = parser.parse_args()
    main(args.evidence, args.paired_touch)
