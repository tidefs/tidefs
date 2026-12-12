#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute joined hosted-read completion wait to disjoint owner activity."""

import argparse
from collections import defaultdict
import json
from math import ceil
from pathlib import Path
from statistics import median


def intersect(lo, hi, spans):
    return sum(max(0, min(hi, end) - max(lo, start)) for start, end in spans)


def disjoint(spans):
    assert all(start <= end for start, end in spans)
    assert all(a[1] <= b[0] for a, b in zip(spans, spans[1:]))


def parse(path):
    owners, workers, phases = {}, {}, defaultdict(list)
    for line in path.read_text().splitlines():
        tag, phase, key, *rest = line.split()
        assert tag == 'QA_DIRECT'
        points = tuple(map(int, rest))
        if phase == 'owner_loop':
            assert key in ('poll', 'receive', 'dispatch', 'complete', 'read_slot') and len(points) == 2
            phases[key].append(points)
        else:
            marks = {'depth_owner': owners, 'depth_worker': workers}[phase]
            assert key not in marks
            marks[key] = points
    assert owners.keys() == workers.keys() and len(owners) == 16
    assert len({point[0] for point in owners.values()}) == 16
    assert phases.keys() == {'poll', 'receive', 'dispatch', 'complete', 'read_slot'}
    outer = sorted(span for name, spans in phases.items() if name != 'read_slot' for span in spans)
    disjoint(outer)
    disjoint(phases['read_slot'])
    success = sorted((o[6], o[9]) for o in owners.values())
    disjoint(success)
    for start, end in phases['read_slot']:
        assert any(lo <= start <= end <= hi for lo, hi in phases['complete'])
    for start, end in success:
        assert any(lo <= start <= end <= hi for lo, hi in phases['read_slot'])
    for key, owner in owners.items():
        _, entered, wire, connected, sending, sent, collection, checked, replying, replied = owner
        received, copying, sealed, terminal, returned = workers[key]
        assert list(owner[1:]) == sorted(owner[1:])
        assert sending <= received <= copying <= sealed <= terminal <= checked
        assert terminal <= returned
        start = min(returned, collection)
        width = collection - start
        spans = {name: intersect(start, collection, phases[name]) for name in ('poll', 'receive', 'dispatch', 'complete')}
        known = sum(spans.values())
        slots = intersect(start, collection, phases['read_slot'])
        earlier = intersect(start, collection, success)
        assert 0 <= earlier <= slots <= spans['complete'] and known <= width
        complete = spans.pop('complete')
        yield dict(spans, prior_reply=earlier, other_read_slot=slots-earlier, other_complete=complete-slots,
                   loop_gap=width-known, post_send=width, status_call=min(collection, returned)-min(collection, terminal),
                   begin_status=collection-min(collection, terminal), total=replied-entered)


def main(root):
    values = defaultdict(list)
    seen = set()
    for line in (root / 'rows.jsonl').read_text().splitlines():
        row = json.loads(line)
        n, p, r = (row[k] for k in ('clients', 'preopen', 'round'))
        assert n in (2, 4) and row['workers'] == row['read_slots'] == n
        assert row['mode'] == 'hosted-unit' and row['mapped'] and row['published_views']
        assert row['phases'] and not row['trace'] and not row['hold_owner']
        assert row['first_read'] == dict(exact_reads=16, eagain_reads=0), row
        assert row['verified_bytes'] == (16 << 20) and row['witnesses'] == 16
        assert row['data_sha256'] == '77c5cb04419a42275ff9c0eca3eefd3a66617ae4645dcbdae10f5662c4ad3835'
        assert (n, p, r) not in seen
        seen.add((n, p, r))
        for spans in parse(root / f'c{n}-p{int(p)}-r{r}.phases'):
            for k, v in spans.items():
                values[n, p, k].append(v / 1000)
    assert seen == {(n, p, r) for n in (2, 4) for p in (False, True) for r in range(1, 7)}
    print('clients preopen span mean_us median_us p95_us nonzero / 96')
    for (n, p, k), points in sorted(values.items()):
        assert len(points) == 96
        print(n, p, k, f'{sum(points)/len(points):.1f}', f'{median(points):.1f}',
              f'{sorted(points)[ceil(.95 * len(points)) - 1]:.1f}', sum(v > 0 for v in points))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('evidence', type=Path)
    main(parser.parse_args().evidence)
