#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare scan admission with uniform and mixed widths in the warm head."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import random
import tempfile

from rotated import load

mixed = load('mixed_byte', Path(__file__).with_name('mixed-byte.py'))
WIDTH = mixed.WIDTH
NARROW = 120 << 10
SMALL = 64 << 10
WARM = mixed.WARM
RESIDENT_BYTES = mixed.HOT * WIDTH
SCAN_COUNT = RESIDENT_BYTES // NARROW


def contents(label, widths):
    return [mixed.contents(label, i)[:width] for i, width in enumerate(widths)]


def observe(pool, trial, build, mode, residents, incoming):
    with ExitStack() as stack:
        bodies = residents + incoming
        paths = [pool.mnt / f'{kind}-{i}' for kind, group in (('hot', residents), ('cold', incoming))
                 for i in range(len(group))]
        readers = [mixed.advised(stack.enter_context(path.open('rb', buffering=0))) for path in paths]
        warm = range(WARM)
        fresh = range(len(residents), len(bodies))
        hot_return = random.Random(420 + trial).sample(warm, len(warm))
        scan_return = random.Random(440 + trial).sample(fresh, len(fresh))

        def read(name, order):
            return mixed.phase(pool, trial, build, mode, name, readers, bodies, order)

        assert mixed.sample(pool)['retained_bytes'] == 0
        fills, _ = read('fill', range(len(residents)))
        assert (fills['fills'], fills['evictions']) == (len(residents), 0), fills
        for i in range(2):
            warm_hits, ready = read(f'warm-{i + 1}', warm)
            assert (warm_hits['hits'], warm_hits['fills'], warm_hits['evictions']) == (WARM, 0, 0), warm_hits
        residency = ready['residency']
        assert residency['whole_files'] == len(residents) and residency['windows'] == 0, residency
        assert residency['whole_file_bytes'] == RESIDENT_BYTES, residency
        assert residency['two_chance_bytes'] == sum(map(len, residents[:WARM])), residency
        assert residency['zero_chance_bytes'] == sum(map(len, residents[WARM:])), residency
        assert ready['retained_bytes'] <= ready['dataset_limit_bytes'] < ready['retained_bytes'] + NARROW
        scan, after_scan = read('scan', fresh)
        assert scan['misses'] == len(fresh), scan
        hot, _ = read('hot-return', hot_return)
        if build == 'candidate' or mode == 'uniform':
            assert (scan['fills'], scan['scan_bypasses'], scan['evictions']) == (0, len(fresh), 0), scan
            assert hot['hits'] == WARM and hot['fills'] == 0, hot
            assert ready['retained_bytes'] == after_scan['retained_bytes']
        else:
            assert scan['fills'] == len(fresh) and hot['hits'] < WARM, (scan, hot)
        admitted, _ = read('scan-return', scan_return)
        if build == 'candidate' or mode == 'uniform':
            assert admitted['fills'] == len(fresh) and admitted['scan_bypasses'] == 0, admitted
        for i in range(3):
            reuse, _ = read(f'scan-reuse-{i + 1}', scan_return)
        assert reuse['hits'] == len(fresh), reuse


def run(control, candidate, scratch, rounds, reverse):
    mixed.require_private_runtime()
    mixed.configure('one')
    widths = {'uniform': [WIDTH] * WARM, 'mixed': [WIDTH, NARROW] * (WARM // 2)}
    residents = {}
    for mode, head in widths.items():
        tail, rest = divmod(RESIDENT_BYTES - sum(head), SMALL)
        assert not rest
        residents[mode] = contents(f'{mode}-hot', head + [SMALL] * tail)
    incoming = contents('cold', [NARROW] * SCAN_COUNT)
    modes = tuple(residents)
    builds = (('control', control), ('candidate', candidate))
    with tempfile.TemporaryDirectory(prefix='mixed-hot-head-', dir=scratch) as root, ExitStack() as stack:
        pools = {}
        for mode in modes:
            pool = mixed.Pool(control, Path(root) / mode, b's')
            stack.callback(pool.close)
            mixed.seed(pool, residents[mode], incoming)
            pools[mode] = pool
        for trial in range(rounds):
            order = modes[::-1] if bool(trial % 2) != reverse else modes
            for mode in order:
                pool = pools[mode]
                arms = builds[::-1] if bool((trial + modes.index(mode)) % 2) != reverse else builds
                for build, cli in arms:
                    pool.cli = cli
                    pool.mount(f'{trial}-{mode}-{build}', '--options', 'noatime')
                    try:
                        observe(pool, trial, build, mode, residents[mode], incoming)
                    finally:
                        pool.export()
        for mode, pool in pools.items():
            for build, cli in builds:
                pool.cli = cli
                pool.mount(f'verify-{build}', '--read-only')
                try:
                    for kind, group in (('hot', residents[mode]), ('cold', incoming)):
                        for i, body in enumerate(group):
                            assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
                finally:
                    pool.export()
    print(json.dumps(dict(verified_files=sum(len(group) + len(incoming) for group in residents.values()) * len(builds))),
          flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('control', 'candidate', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=(1, 3), type=int, default=3)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__
    run(*(p.resolve(strict=True) for p in (args.control, args.candidate, args.scratch)), args.rounds, args.reverse)
