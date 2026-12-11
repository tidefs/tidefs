#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Summarize only the timed directory handles, not recovery traffic."""
import argparse
from collections import Counter, defaultdict
from pathlib import Path
from statistics import median


def describe(label, values):
    ordered = sorted(values)
    p95 = ordered[(95 * len(ordered) + 99) // 100 - 1]
    print(f'{label}: median={median(ordered) / 1e6:.6f} ms p95={p95 / 1e6:.6f} ms')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('holder_log', type=Path)
    args = parser.parse_args()
    opens = []
    reads = defaultdict(list)
    for line in args.holder_log.read_text().splitlines():
        if not line.startswith('directory-trace '):
            continue
        _, phase, fh, offset, wait, reply = line.split()
        fh, offset, wait, reply = map(int, (fh, offset, wait, reply))
        if phase == 'open':
            if offset != 0:
                raise ValueError(f'unexpected open offset: {line}')
            opens.append((fh, wait, reply))
        elif phase == 'read':
            reads[fh].append((offset, wait, reply))
        else:
            raise ValueError(f'unexpected phase: {line}')
    # The consumer opens an anchor, does eight warmups, then times 96 fresh
    # handles. Refuse an incomplete trace instead of including later checks.
    timed = opens[9:105]
    if len(timed) != 96 or reads[opens[0][0]] or len({fh for fh, _, _ in timed}) != 96:
        raise ValueError('incomplete or unexpected timing handle sequence')
    if any(not reads[fh] or reads[fh][0][0] != 0 for fh, _, _ in timed):
        raise ValueError('missing first page on timed handle')
    shapes = Counter(tuple(offset for offset, _, _ in reads[fh]) for fh, _, _ in timed)
    print(f'timed handles={len(timed)}, READDIR offset sequences={dict(shapes)}')
    describe('open confirmation', [wait for _, wait, _ in timed])
    describe('open local/reply', [reply for _, _, reply in timed])
    for offset in sorted({offset for offsets in shapes for offset in offsets}):
        records = [(wait, reply) for fh, _, _ in timed for at, wait, reply in reads[fh] if at == offset]
        describe(f'read offset {offset} barrier', [wait for wait, _ in records])
        describe(f'read offset {offset} local/reply', [reply for _, reply in records])
    waiting = [wait + sum(cost for _, cost, _ in reads[fh]) for fh, wait, _ in timed]
    replying = [reply + sum(cost for _, _, cost in reads[fh]) for fh, _, reply in timed]
    describe('summed confirmation per operation', waiting)
    describe('summed local/reply per operation', replying)
    print(f'confirmation share of traced handler time={sum(waiting) / (sum(waiting) + sum(replying)):.3%}')


if __name__ == '__main__':
    main()
