#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure whole-file residency for holes, written zeros and nonzero data."""

import argparse
from contextlib import ExitStack
import errno
from hashlib import file_digest
import json
import os
from pathlib import Path
from random import Random
import subprocess as sp
from tempfile import TemporaryDirectory

from overlap_fixture import WHOLE, open_reader, read, sample
from run import Pool, configure, require_private_runtime

KINDS = ('hole', 'written-zero', 'dense')
ARRIVALS = 16
ZERO = bytes(WHOLE)
FIELDS = ('hits', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes',
          'evictions', 'evicted_bytes', 'scan_bypasses', 'sibling_grants')


def first_data(fd):
    try:
        return os.lseek(fd, 0, os.SEEK_DATA)
    except OSError as error:
        if error.errno != errno.ENXIO:
            raise
        return None


def seed(pool, anchors, arrivals):
    pool.seed()
    pool.mount('seed-files', '--options', 'noatime')
    for name, body in anchors.items():
        with (pool.mnt / name).open('xb') as f:
            assert f.write(body) == WHOLE
    for kind, group in arrivals.items():
        for name, body in group.items():
            with (pool.mnt / name).open('xb') as f:
                if kind == 'hole':
                    f.truncate(WHOLE)
                else:
                    assert f.write(body) == WHOLE
    sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
    pool.export()


def member_digest(pool):
    with pool.member.open('rb') as member:
        return file_digest(member, 'sha256').hexdigest()


def arm(pool, anchor_count, anchors, group, kind, reverse):
    label = f'{anchor_count}-{kind}'
    pool.mount(label, '--read-only', '--options', 'noatime')
    selected = dict(list(anchors.items())[:anchor_count])
    files = selected | group
    rows = {}
    with ExitStack() as stack:
        fds = {name: open_reader(stack, pool, name) for name in files}
        layout = {'first_data': [first_data(fds[name]) for name in group],
                  'st_blocks': [os.fstat(fds[name]).st_blocks for name in group]}
        assert all(os.fstat(fd).st_size == WHOLE for fd in fds.values())
        # Keep the origin of the bytes separate from Linux's sparse seek view.
        if kind != 'written-zero':
            assert all(offset == (None if kind == 'hole' else 0)
                       for offset in layout['first_data']), (kind, layout)
        before, _, charge = sample(pool)
        assert charge == 0, charge

        def sweep(label, sequence):
            nonlocal before
            for name in sequence:
                read(fds[name], files[name])
            after, resident, charge = sample(pool)
            delta = {key: after[key] - before[key] for key in FIELDS}
            assert delta['hits'] + delta['misses'] == len(sequence), (label, delta)
            assert delta['miss_requested_bytes'] == delta['misses'] * WHOLE, (label, delta)
            assert delta['sibling_grants'] == 0 and resident['windows'] == 0, (label, delta, resident)
            rows[label] = dict(reads=len(sequence), activity=delta, charge=charge,
                               whole_files=resident['whole_files'], payload_bytes=resident['whole_file_bytes'],
                               table_bytes=resident['table_bytes'], two_chance_bytes=resident['two_chance_bytes'])
            before = after
            return resident

        for i in range(3):
            primed = sweep(f'prime-{i+1}', selected)
        assert primed['whole_files'] == anchor_count
        assert primed['two_chance_bytes'] == anchor_count * WHOLE
        for i in range(3):
            sweep(f'arrival-{i+1}', group)
        anchor_return = list(selected)
        Random(94).shuffle(anchor_return)
        sweep('anchor-return', anchor_return)
        sweep('arrival-return', group)
        assert all(os.pread(fds[name], 1, WHOLE) == b'' for name in group)
    pool.export()
    pool.mount(f'verify-{label}', '--read-only', '--options', 'noatime')
    for name, body in files.items():
        assert (pool.mnt / name).read_bytes() == body, name
    pool.export()
    return dict(anchors=anchor_count, kind=kind, reverse=reverse, layout=layout, phases=rows,
                eof_checks=len(group), verified_files=len(files))


def main(args):
    require_private_runtime()
    configure('one')
    anchors = {f'anchor-{i}': bytes([i+1]) * WHOLE for i in range(127)}
    arrivals = {kind: {f'{kind}-{i}': bytes([i+129]) * WHOLE if kind == 'dense' else ZERO
                      for i in range(ARRIVALS)} for kind in KINDS}
    with TemporaryDirectory(prefix='sparse-whole-file-', dir=args.scratch) as root:
        pool = Pool(args.cli, Path(root) / 'pool', b's')
        try:
            seed(pool, anchors, arrivals)
            sealed = member_digest(pool)
            sizes = (127, 63) if args.reverse else (63, 127)
            kinds = KINDS[::-1] if args.reverse else KINDS
            for n in sizes:
                for kind in kinds:
                    result = arm(pool, n, anchors, arrivals[kind], kind, args.reverse)
                    assert member_digest(pool) == sealed
                    print(json.dumps(result), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda name: Path(name).resolve(strict=True))
    parser.add_argument('scratch', type=lambda name: Path(name).resolve(strict=True))
    parser.add_argument('--reverse', action='store_true', help='reverse the size and arrival order')
    args = parser.parse_args()
    assert __debug__
    main(args)
