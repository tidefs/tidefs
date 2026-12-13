#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join archive member syncs to FUSE callbacks and symbolicate the pinned CLI."""

import argparse
from collections import Counter
import heapq
import json
from pathlib import Path
import struct
import subprocess

EVENT = struct.Struct('<6Qq2I')
STACK = struct.Struct('<QQII48Q')
REQUEST, REPLY, PWRITE, FSYNC, FDATASYNC = 1, 2, 4, 5, 6
OPCODES = {16: 'WRITE', 20: 'FSYNC', 25: 'FLUSH', 30: 'FSYNCDIR'}
# Specific operations first: several share the same Pool append helper.
SITES = (
    'publish_sparse_patch_batch', 'sync_raw_checkpoint_prepare',
    'publish_single_raw_checkpoint', 'finish_canonical_root_dependencies',
    'persist_latest_filesystem_table', 'sync_strict_pool_authority',
    'put_prepublication_batch_and_dependent', 'put_prepublication_metadata_batch',
    'put_inner',
)


def summarize(directory, cli, windows, seal_lengths):
    stacks = {}
    for start, end, kind, count, *pcs in STACK.iter_unpack((directory / 'sync-stacks.bin').read_bytes()):
        key = start, end, kind
        if key in stacks or not 1 <= count <= len(pcs) or end < start:
            raise ValueError(f'bad or duplicate stack at {key}')
        stacks[key] = tuple(pcs[:count])
    requests, replies, member_io = {}, {}, []
    barriers = []
    for start, end, unique, _, _, length, result, kind, opcode in EVENT.iter_unpack((directory / 'events.bin').read_bytes()):
        if kind == REQUEST:
            requests[unique] = end, opcode
        elif kind == REPLY:
            replies[unique] = start
        elif kind == PWRITE:
            member_io.append((start, end, kind, length, result))
        elif kind in (FSYNC, FDATASYNC):
            if result != 0:
                raise ValueError(f'member sync returned {result} at {start}')
            barriers.append((start, end, kind))
            member_io.append((start, end, kind, length, result))
    if Counter(barriers) != Counter(stacks.keys()):
        raise ValueError('each member sync must have exactly one stack')

    completed = iter(sorted((begin, replies[u], u, opcode)
                            for u, (begin, opcode) in requests.items() if u in replies))
    request = next(completed, None)
    active = {}
    expires = []
    symbols = {}
    totals = Counter()
    elapsed = Counter()
    closes = {}
    for start, end, kind, length, result in sorted(member_io):
        while request is not None and request[0] <= start:
            _, reply, unique, opcode = request
            active[unique] = reply, opcode
            heapq.heappush(expires, (reply, unique))
            request = next(completed, None)
        while expires and expires[0][0] < start:
            _, unique = heapq.heappop(expires)
            active.pop(unique)
        matches = [(unique, opcode) for unique, (reply, opcode) in active.items() if end <= reply]
        if len(matches) == 1:
            unique, opcode = matches[0]
            callback = OPCODES.get(opcode, f'opcode-{opcode}')
            if callback == 'FLUSH' and windows['extract'][0] <= start <= end <= windows['extract'][1]:
                closes.setdefault(unique, []).append((kind, length, result))
        else:
            callback = 'ambiguous' if matches else 'unjoined'
        if kind == PWRITE:
            continue
        pcs = stacks[start, end, kind]
        if pcs not in symbols:
            frames = subprocess.check_output(['addr2line', '-Cfi', '-e', cli, *map(hex, pcs)],
                                             text=True, timeout=30).splitlines()[::2]
            symbols[pcs] = next((site for site in SITES if any('::' + site in frame for frame in frames)),
                                'other')
        phase = next((phase for phase, (begin, finish) in windows.items()
                      if begin <= start <= end <= finish), 'outside')
        row = phase, callback, symbols[pcs], 'fsync' if kind == FSYNC else 'fdatasync'
        totals[row] += 1
        elapsed[row] += end - start
    if seal_lengths is not None:
        lengths = [io[0][1] for io in closes.values()
                   if len(io) == 2 and io[0][0] == PWRITE and io[0][1] == io[0][2]
                   and io[1][0] in (FSYNC, FDATASYNC)]
        if not lengths:
            raise ValueError('no extraction closes with one complete write followed by one sync')
        with seal_lengths.open('x') as out:
            out.writelines(f'{size}\n' for size in lengths)
    for row, count in sorted(totals.items()):
        print(json.dumps(dict(zip(('phase', 'callback', 'site', 'syscall'), row),
                              count=count, seconds=round(elapsed[row] / 1e9, 6))))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('trace_dir', type=Path)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('run_log', type=Path)
    parser.add_argument('--seal-lengths', type=Path, help='write lengths from single-write, single-sync extraction closes')
    args = parser.parse_args()
    windows = {row['action']: row['window'] for row in
               (json.loads(line) for line in args.run_log.read_text().splitlines() if line.startswith('{'))
               if 'window' in row and row['action'] in ('extract', 'sync-cut')}
    if set(windows) != {'extract', 'sync-cut'}:
        parser.error('run log must include the extract and sync-cut trace windows')
    summarize(args.trace_dir, args.tidefsctl, windows, args.seal_lengths)


if __name__ == '__main__':
    main()
