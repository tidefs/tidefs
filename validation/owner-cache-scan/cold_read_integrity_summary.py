#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check and summarize the ordinary inline chunk timing trace."""

import json
from collections import defaultdict, Counter
from pathlib import Path
from statistics import median
import sys

INLINE = ('miss', 'inline_owner', 'inline_inode', 'inline_layout', 'chunk_start',
          'receipt_first', 'member_start', 'raw_header', 'raw_header_done', 'raw_tail', 'raw_tail_done',
          'frame_verify', 'compact_hash', 'compact_hashed', 'trailer_hash', 'trailer_hashed', 'frame_verified',
          'placement_hash', 'placement_hashed', 'receipt_second', 'receipt_done', 'fs_reused_checksum',
          'fs_decode', 'chunk_end', 'inline_data', 'inline_reply', 'done')
PHASES = {'receipt observations': (('receipt_first', 'member_start'), ('receipt_second', 'receipt_done')),
          'positioned transfers': (('raw_header', 'raw_header_done'), ('raw_tail', 'raw_tail_done')),
          'Store compact hash': (('compact_hash', 'compact_hashed'),),
          'Store trailer hashes': (('trailer_hash', 'trailer_hashed'),),
          'Store other verification': (('frame_verify', 'compact_hash'), ('compact_hashed', 'trailer_hash'), ('trailer_hashed', 'frame_verified')),
          'Pool placement hash': (('placement_hash', 'placement_hashed'),),
          'filesystem decode': (('fs_decode', 'chunk_end'),),
          'other chunk work': (('chunk_start', 'receipt_first'), ('member_start', 'raw_header'),
                               ('raw_header_done', 'raw_tail'), ('raw_tail_done', 'frame_verify'),
                               ('frame_verified', 'placement_hash'), ('placement_hashed', 'receipt_second'),
                               ('receipt_done', 'fs_decode')),
          'whole chunk': (('chunk_start', 'chunk_end'),),
          'layout': (('inline_inode', 'inline_layout'),),
          'outside chunk': (('miss', 'chunk_start'), ('chunk_end', 'done')),
          'miss through reply': (('miss', 'done'),)}

def intervals(folder, trial, expected):
    path = folder / f'{trial}.stages'
    want = list(map(int, path.with_suffix('.inodes').read_text().split()))
    assert len(set(want)) == len(want) == 381
    wanted = set(want)
    observed = defaultdict(list)
    for line in path.read_text().splitlines():
        inode, tag, stamp = line.split()
        inode = int(inode)
        if inode in wanted:
            observed[inode].append((tag, int(stamp)))
    patterns = Counter(tuple(tag for tag, _ in observed[ino]) for ino in want)
    assert patterns == {expected: len(want)}, (path, patterns)
    for ino in want:
        samples = dict(observed[ino])
        stamps = tuple(samples[tag] for tag in expected)
        assert all(a <= b for a,b in zip(stamps, stamps[1:])), (ino, observed[ino])
        yield samples


def interpret(path):
    path = Path(path)
    rows = list(map(json.loads, path.read_text().splitlines()))
    assert rows.pop() == {'verified_files': 508}
    scan = [r for r in rows if r['mode'] == 'scan']
    assert scan and len({r['trial'] for r in scan}) == len(scan)
    dur = lambda a, b: b-a
    print(path.name, 'warm p95 overlap ms', round(median(r['overlap_application']['p95_ns'] for r in scan)/1e6, 3),
          'scan MiB/s', round(median(r['scan_reads'] / 8 * 1e9 / r['scan_span_ns'] for r in scan), 2),
          'peak % steal', round(100 * max(r['guest_steal_ticks']/r['guest_cpu_ticks'] for r in rows), 2))
    folder = path.with_suffix('.stages')
    if not folder.is_dir():
        return
    all_stages = defaultdict(list)
    for row in scan:
        assert row['scan_reads'] == 381 and row['charge'] == 16_657_680
        assert row['counters']['fixed_reads_deferred'] == 0
        samples = list(intervals(folder, row['trial'], INLINE))
        total = sum(dur(row['miss'],row['done']) for row in samples)
        assert total <= row['scan_application']['sum_ns'], (path, total, row['scan_application'])
        for label, pairs in PHASES.items():
            all_stages[label].extend(sum(x[r]-x[l] for l,r in pairs) for x in samples)
        print(' trial', row['trial'], 'mean us miss:done', round(total / len(samples) / 1000, 1),
              'mean us scanner pread', round(row['scan_application']['sum_ns'] / len(samples) / 1000, 1))
    assert sum(map(sum, list(all_stages.values())[:8])) == sum(all_stages['whole chunk'])
    for label, ns in all_stages.items():
        assert len(ns) == len(scan)*381
        print(f' {label:<26s} mean {sum(ns)/len(ns)/1e3:7.1f}  p50 {median(ns)/1e3:7.1f} µs')


if __name__ == '__main__':
    for p in sys.argv[1:]:
        interpret(p)
