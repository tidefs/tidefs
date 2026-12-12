#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join completed owner scopes to exact buffered sequential passes."""

import argparse
import json
from pathlib import Path
import re
from statistics import median

PHASES = ('receipt_before', 'receipt_after', 'member_read', 'payload64', 'trailer',
          'placement_digest', 'filesystem', 'reply_copy', 'other_in_chunk', 'outside_chunk')


def run(directory):
    groups = [[], []]
    seen = set()
    for line in (directory / 'rows.jsonl').read_text().splitlines():
        run = json.loads(line)
        n = run['round']
        assert n not in seen and run['arm'] == 'retained' and run['digest_phases'] and not run['trace']
        seen.add(n)
        assert run['size'] == 64 << 20 and len(run['passes']) == 2
        assert run['sha256'] == '9d6197fdb0a4b645b01df20249224c9e58909289c010b7cbe5d0f1a7e8f0365f'
        lines = (directory / f'phases-{n}.log').read_text().splitlines()
        assert lines.pop() == 'QA_BUFFERED complete 1024' and len(lines) == 1024
        windows = [[], []]
        for entry in lines:
            match = re.fullmatch(r'QA_BUFFERED (\d+) (\d+) (\[.*\]) (\[.*\])', entry)
            assert match, entry
            t, total = map(int, match.groups()[:2])
            spans, counts = map(json.loads, match.groups()[2:])
            assert counts == [1, 1, 2, 1, 1, 1, 1, 1], counts
            assert len(spans) == 8 and all(x > 0 for x in spans) and sum(spans) <= total
            where = [i for i, p in enumerate(run['passes']) if p['start_ns'] <= t and t + total < p['end_ns']]
            assert len(where) == 1, (n, entry, run['passes'])
            windows[where[0]].append((t, total, spans))
        for i, (p, items) in enumerate(zip(run['passes'], windows)):
            assert len(items) == 512
            items.sort()
            assert all(t + total <= next_start for (t, total, _), (next_start, _, _) in zip(items, items[1:])), n
            owner = sum(total for _, total, _ in items)
            joined = [sum(col) for col in zip(*(spans for _, _, spans in items))]
            wall = p['end_ns'] - p['start_ns']
            phases = joined + [owner - sum(joined), wall - owner]
            assert all(x >= 0 for x in phases)
            hashes = sum(joined[3:6])
            groups[i].append(([x / 1e6 for x in phases], hashes / wall, p['steal_pct']))
    assert seen == set(range(1, 7)), seen
    for label, group in zip(('first', 'repeat'), groups):
        stages, shares, steal = zip(*group)
        print(label, '512 chunks per pass; six diagnostic passes; ms median [min, max]')
        for name, durations in zip(PHASES, zip(*stages)):
            print(f'  {name:16s} {median(durations):6.2f} [{min(durations):.2f}, {max(durations):.2f}]')
        print('  wall median', round(median(map(sum, stages)), 2), 'three hash share median pct', round(100 * median(shares), 1),
              'max steal pct', round(max(steal), 2))
        for single, label in ((3, 'payload64'), (4, 'both trailer transcripts'), (5, 'placement digest')):
            ratios = [sum(row) / (sum(row) - row[single]) for row in stages]
            print(f'  zero {label} isolated median ceiling {median(ratios):.2f}x')
        print(f'  zero all three hash scopes isolated median ceiling {median(1 / (1 - share) for share in shares):.2f}x')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path)
    run(parser.parse_args().directory)
