#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Validate verification spans within each exact hosted read completion."""

import argparse
from collections import defaultdict
import json
from math import ceil
from pathlib import Path
from statistics import median


def phases(path, exact_reads, complete):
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
        start, ready, mapped, receipt, bound, hashing, hashed = verified[str(id_)]
        timeline = (entered, wire, connected, sending, sent, collection, start, ready, mapped,
                    receipt, bound, hashing, hashed, checked, recheck, replied)
        if not complete:
            continue
        assert timeline == tuple(sorted(timeline)) and entered > 0, (path, id_)
        assert sending <= received <= copying <= sealed <= terminal <= ready and terminal <= returned
        yield {
            'status_poll': ready - start, 'seal_length_map': mapped - ready,
            'receipt': bound - receipt, 'unit_framing': hashing - bound, 'unit_hash': hashed - hashing,
            'other': (start - collection) + (receipt - mapped) + (checked - hashed),
            'total_verify': checked - collection,
        }


def main(root):
    values = defaultdict(list)
    seen = set()
    for line in (root / 'rows.jsonl').read_text().splitlines():
        row = json.loads(line)
        n, p, r = (row[k] for k in ('clients', 'preopen', 'round'))
        assert n in (2, 4) and row['workers'] == row['read_slots'] == n
        assert row['mode'] == 'hosted-unit' and row['mapped'] and row['published_views']
        assert row['phases'] and not row['trace'] and not row['hold_owner']
        exact, refused = (row['first_read'][k] for k in ('exact_reads', 'eagain_reads'))
        assert 0 <= exact <= 16 and exact + refused == 16, row
        assert row['verified_bytes'] == (16 << 20) and row['witnesses'] == 16
        assert row['data_sha256'] == '77c5cb04419a42275ff9c0eca3eefd3a66617ae4645dcbdae10f5662c4ad3835'
        assert (n, p, r) not in seen
        seen.add((n, p, r))
        observed = list(phases(root / f'c{n}-p{int(p)}-r{r}.phases', exact, complete=not refused))
        if refused:
            print('incomplete batch', n, p, r, 'exact with matching spans', exact, 'EAGAIN', refused)
            continue
        for spans in observed:
            assert sum(v for k, v in spans.items() if k != 'total_verify') == spans['total_verify']
            for k, v in spans.items():
                values[n, p, k].append(v / 1000)
    assert seen == {(n, p, r) for n in (2, 4) for p in (False, True) for r in range(1, 7)}
    print('clients preopen stage complete_reads mean_us median_us p95_us')
    for (n, p, k), points in sorted(values.items()):
        assert points and len(points) % 16 == 0
        print(n, p, k, len(points), f'{sum(points)/len(points):.1f}', f'{median(points):.1f}',
              f'{sorted(points)[ceil(.95 * len(points)) - 1]:.1f}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('evidence', type=Path)
    main(parser.parse_args().evidence)
