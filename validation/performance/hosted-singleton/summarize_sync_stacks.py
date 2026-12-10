#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join successful member sync events to their pinned ELF call stacks."""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import struct
import subprocess

from summarize_trace import bounds, load, occupied

STACK = struct.Struct('<2Q2I48Q')


def load_stacks(path):
    captured = {}
    for start, end, kind, size, *pcs in STACK.iter_unpack(path.read_bytes()):
        key = (start, end, kind)
        if key in captured or not (0 < size < len(pcs)) or not all(pcs[:size]) or any(pcs[size:]):
            raise ValueError(f'{path}: duplicate or invalid frame record')
        captured[key] = tuple(pcs[:size])
    return captured


def symbolicate(binary, addresses):
    if not addresses:
        return {}
    with binary.open('rb') as handle:
        if handle.read(4) != b'\x7fELF':
            raise ValueError(f'{binary}: expected pinned ELF')
    addresses = sorted(addresses)
    frames = subprocess.run(['addr2line', '-f', '-C', '-e', binary], check=True, text=True,
                            input=''.join(f'{pc:x}\n' for pc in addresses),
                            stdout=subprocess.PIPE).stdout.splitlines()
    if len(frames) != 2 * len(addresses):
        raise ValueError(f'{binary}: unexpected addr2line response')
    return dict(zip(addresses, frames[::2]))


def read_role(path, role, binary, window):
    stack_path = path / f'{role}.stacks'
    stacks = load_stacks(stack_path)
    media = [(event[0], event[1], event[7]) for event in load(path / f'{role}.bin')
             if event[7] in (5, 6) and event[6] == 0]
    if len(media) != len(stacks) or set(media) != stacks.keys():
        raise ValueError(f'{path}/{role}: unsuccessful or unmatched sync events')
    start, end = window
    clipped = [(t0, t1, kind) for t0, t1, kind in media if start <= t0 < end]
    symbols = symbolicate(binary, {pc for key in clipped for pc in stacks[key]})
    grouped = defaultdict(list)
    for t0, t1, kind in clipped:
        pcs = stacks[t0, t1, kind]
        grouped[kind, pcs].append((t0, t1))
    traces = [{'syscall': 'fsync' if kind == 5 else 'fdatasync',
               'frames': [{'pc': f'{pc:x}', 'symbol': symbols[pc]} for pc in pcs],
               'windows_ns': windows,
               'wall_union_ms': round(occupied(bounds(windows, start, end)) / 1e6, 3)}
              for (kind, pcs), windows in sorted(grouped.items(), key=lambda item: (-len(item[1]), item[0]))]
    return {'syncs': len(clipped), 'wall_union_ms': round(occupied(bounds(
        [(t0, t1) for t0, t1, _ in clipped], start, end)) / 1e6, 3), 'stacks': traces}


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('owner', type=Path)
    parser.add_argument('provider', type=Path)
    parser.add_argument('rows', type=Path, nargs='+')
    args = parser.parse_args()
    for path in args.rows:
        window = json.loads((path / 'app.json').read_text())['window']
        print(json.dumps({'row': path.name, 'window': window,
                          'owner': read_role(path, 'owner', args.owner, window),
                          'provider': read_role(path, 'provider', args.provider, window)}))
