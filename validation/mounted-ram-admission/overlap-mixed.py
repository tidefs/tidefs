#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare three cache builds over the same repeated mixed reads on one mount."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import tempfile

from run import Pool, configure, require_private_runtime
from overlap_fixture import CAP, FIELDS, PAGE, WHOLE, WIDTH, open_reader, read, sample, seed_files

ROUNDS = 24
LAG = 4
COUNTERS = ('window_hits', 'window_fills', 'window_fill_bytes') + FIELDS


def pattern(index):
    # Include separated pairs as a control, alternating outside edges
    # independently of the size of the arriving whole file.
    lower, upper = (16, 20) if index % 3 == 2 else (16, 18)
    return (lower, upper, upper + 1) if index % 2 == 0 else (upper, lower, lower - 1)


def measure(pool, files, ballast, edges, entrants):
    with ExitStack() as stack:
        readers = {name: open_reader(stack, pool, name) for name in files}

        def reads(ops):
            for name, offset, length in ops:
                read(readers[name], files[name][offset:offset + length], offset)

        def whole(name):
            return (name, 0, len(files[name]))

        def windows(name, pages):
            return [(name, p * PAGE, WIDTH) for p in pages]

        reads(map(whole, ballast))
        counts, resident, charge = sample(pool, cache_only=True)
        assert resident['whole_files'] == len(ballast) and resident['windows'] == 0, resident
        assert len(ballast) * WHOLE <= charge < CAP, charge
        assert counts['hits'] == 0 and counts['misses'] == counts['fills'] == len(ballast), counts
        opening_charge = charge

        def step(ops):
            nonlocal counts
            reads(ops)
            after, _, charge = sample(pool, cache_only=True)
            delta = {key: after[key] - counts[key] for key in COUNTERS}
            counts = after
            assert min(delta.values()) >= 0 and delta['hits'] + delta['misses'] == len(ops), (ops, delta)
            return dict(reads=len(ops), charge=charge, activity=delta)

        rows = []
        for sweep in range(2):
            for i, (name, entrant) in enumerate(zip(edges, entrants, strict=True)):
                low, preferred, incoming = pattern(i)
                stages = dict(pair=step(windows(name, (low, low, preferred, preferred, preferred))),
                              edge=step(windows(name, (incoming, incoming))),
                              arrival=step([whole(entrant)]),
                              regular=step([whole(ballast[i]), whole(ballast[-1 - i])]))
                if sweep or i >= LAG:
                    j = (i - LAG) % ROUNDS
                    _, hot, outer = pattern(j)
                    stages['preferred'] = step(windows(edges[j], (hot,)))
                    stages['outer'] = step(windows(edges[j], (outer,)))
                    stages['whole_return'] = step([whole(entrants[j])])
                rows.append(dict(sweep=sweep, turn=i, width=len(files[entrant]), stages=stages))
        return dict(opening_charge=opening_charge, turns=rows)


def run(before, shift, reclaim, scratch, reverse):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    rng = random.Random(584)
    ballast = [f'whole-{i}' for i in range(127)]
    edges = [f'edge-{i}' for i in range(ROUNDS)]
    entrants = [f'arrival-{i}' for i in range(ROUNDS)]
    widths = (100, 104, 96, 112)
    files = {name: rng.randbytes(WHOLE) for name in ballast}
    files.update({name: rng.randbytes(256 << 10) for name in edges})
    files.update({name: rng.randbytes(widths[i % len(widths)] << 10) for i, name in enumerate(entrants)})
    with tempfile.TemporaryDirectory(prefix='overlap-mixed-', dir=scratch) as root:
        pool = Pool(before, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-mixed', '--options', 'noatime')
            seed_files(pool, files)
            pool.export()
            builds = [('before', before), ('shift', shift), ('reclaim', reclaim)]
            if reverse:
                builds.reverse()
            for label, binary in builds:
                pool.cli = binary
                pool.mount(label, '--options', 'noatime')
                result = measure(pool, files, ballast, edges, entrants)
                pool.export()
                pool.mount(f'verify-{label}', '--read-only')
                for name, body in files.items():
                    assert (pool.mnt / name).read_bytes() == body, (label, name)
                pool.export()
                print(json.dumps(dict(build=label, verified_files=len(files), **result)), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('before', 'shift', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--reclaim', required=True, type=Path)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__
    run(*(p.resolve(strict=True) for p in (args.before, args.shift, args.reclaim, args.scratch)), args.reverse)
