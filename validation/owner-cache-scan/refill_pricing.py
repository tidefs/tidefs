#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare weighted replacement through a mounted owner at its byte limit."""

import argparse
from collections import deque
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from cross_pool_watch import timings
from interleaved import Pool, advised, configure, contents, require_private_runtime, seed
from simultaneous import checked_pread, check_status

MODES = ('cold', 'one-chance', 'two-victims')
TURNS = 32


def snapshot(pool):
    status = pool.status()
    activity = check_status(status)
    assert activity is not None, status
    result = status['mounted_read_cache']
    return result['activity'], result['residency'], result['retained_bytes']


def measure(pool, bodies, mode):
    source, newcomers = bodies
    wanted = {f'hot-{i}': data for i, data in enumerate(source)}
    wanted.update({f'cold-{i}': data for i, data in enumerate(newcomers)})
    current = deque(f'hot-{i}' for i in range(len(source)))
    width = len(source[0])
    with ExitStack() as stack:
        readers = {name: advised(stack.enter_context((pool.mnt / name).open('rb', buffering=0))) for name in wanted}

        def pread(name):
            return checked_pread(readers[name], wanted[name])

        for name in current:
            pread(name)
        before, residency, charge = snapshot(pool)
        assert residency['whole_files'] == len(current) and residency['windows'] == 0, residency
        assert residency['zero_chance_bytes'] == len(current) * width, residency
        assert charge <= 16 << 20 < charge + width, charge
        reads = []
        for i in range(len(newcomers)):
            if mode != 'cold':
                for name in current:
                    pread(name)
            name = f'cold-{i}'
            reads.append(pread(name))
            oldest = current.popleft()
            current.append(name)
        after, residency, charged_after = snapshot(pool)
        victims = len(newcomers) + (mode == 'two-victims')
        activity = {key: after[key] - before[key] for key in (
            'hits', 'hit_bytes', 'misses', 'fills', 'refused_fills', 'scan_bypasses', 'evictions', 'evicted_bytes')}
        hits = 0 if mode == 'cold' else len(source) * len(newcomers)
        assert activity == dict(hits=hits, hit_bytes=hits * width, misses=len(newcomers), fills=len(newcomers),
                                refused_fills=0, scan_bypasses=0, evictions=victims, evicted_bytes=victims * width), activity
        assert charged_after == charge, (charge, charged_after)
        assert residency['whole_files'] == len(source) - (mode == 'two-victims'), residency
        assert residency['zero_chance_bytes'] == len(source) * width, residency
        # Check the tail fill still hits and a known victim no longer hits.
        pread(name)
        tail, _, _ = snapshot(pool)
        assert tail['hits'] == after['hits'] + 1 and tail['fills'] == after['fills'], tail
        pread(oldest)
        last, _, _ = snapshot(pool)
        assert last['misses'] == tail['misses'] + 1 and last['hits'] == tail['hits'], last
    return dict(refills=timings(reads), charge=charge, activity=activity)


def run(cli, scratch, rounds, reverse):
    require_private_runtime()
    configure('one')
    regular = ([contents('hot', i) for i in range(127)], [contents('cold', i) for i in range(TURNS)])
    multi = ([contents('hot', i)[:65536] for i in range(255)], [contents('cold', 0)])
    with tempfile.TemporaryDirectory(prefix='refill-pricing-', dir=scratch) as root, ExitStack() as stack:
        pools = {tag: Pool(cli, Path(root) / tag, b's') for tag in ('regular', 'multi')}
        fixtures = {'regular': regular, 'multi': multi}
        for tag, pool in pools.items():
            stack.callback(pool.close)
            seed(pool, *fixtures[tag])
        modes = MODES[::-1] if reverse else MODES
        for j in range(rounds):
            k = j % len(modes)
            for mode in modes[k:] + modes[:k]:
                tag = 'multi' if mode == 'two-victims' else 'regular'
                pool = pools[tag]
                pool.mount(f'{j}-{mode}', '--options', 'noatime')
                try:
                    row = measure(pool, fixtures[tag], mode)
                    print(json.dumps(dict(round=j, mode=mode, **row)), flush=True)
                finally:
                    pool.export()
        verified = 0
        for tag, pool in pools.items():
            pool.mount('verify', '--read-only')
            try:
                for kind, members in zip(('hot', 'cold'), fixtures[tag], strict=True):
                    for i, body in enumerate(members):
                        assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
                        verified += 1
            finally:
                pool.export()
        print(json.dumps(dict(verified_files=verified)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, default=6)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__ and args.rounds > 0
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reverse)
