#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read equal-volume scans with different file widths under owner byte pressure."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import tempfile

from rotated import load

mixed = load('mixed_byte', Path(__file__).with_name('mixed-byte.py'))

HOT, UNEQUAL_TAIL, WARM, WIDTH = mixed.HOT, mixed.UNEQUAL_TAIL, mixed.WARM, mixed.WIDTH

NARROW = 120 << 10
PAIRS = 64
UNIFORM = PAIRS * (WIDTH + NARROW) // WIDTH
MODES = ('uniform', 'wide-first', 'narrow-first')


def scans():
    uniform = range(UNIFORM)
    variable = range(UNIFORM, UNIFORM + 2 * PAIRS)
    return {
        'uniform': uniform,
        'wide-first': variable,
        'narrow-first': [i for j in range(PAIRS) for i in (UNIFORM + 2 * j + 1, UNIFORM + 2 * j)],
    }


def observe(pool, trial, build, mode, hot, cold, scan):
    with ExitStack() as stack:
        readers = [mixed.advised(stack.enter_context((pool.mnt / f'{kind}-{i}').open('rb', buffering=0)))
                   for kind, bodies in (('hot', hot), ('cold', cold)) for i in range(len(bodies))]
        bodies = hot + cold
        warm = range(WARM)
        hot_return = list(warm)
        random.Random(420 + trial).shuffle(hot_return)
        incoming = [len(hot) + i for i in scan]
        reuse = sorted(incoming)
        random.Random(440 + trial).shuffle(reuse)

        def read(name, order):
            return mixed.phase(pool, trial, build, mode, name, readers, bodies, order)

        assert mixed.sample(pool)['retained_bytes'] == 0
        filled, _ = read('fill', range(len(hot)))
        assert (filled['fills'], filled['evictions']) == (len(hot), 0), filled
        for i in range(2):
            activity, ready = read(f'warm-{i + 1}', warm)
            assert (activity['hits'], activity['fills'], activity['evictions']) == (WARM, 0, 0), activity
        residency = ready['residency']
        assert residency['whole_files'] == len(hot) and residency['windows'] == 0, residency
        assert residency['whole_file_bytes'] == HOT * WIDTH, residency
        assert residency['two_chance_bytes'] == WARM * WIDTH, residency
        assert residency['zero_chance_bytes'] == UNEQUAL_TAIL * (WIDTH // 2), residency
        assert ready['retained_bytes'] <= ready['dataset_limit_bytes'] < ready['retained_bytes'] + NARROW, ready
        scanned, after_scan = read('scan', incoming)
        assert scanned['misses'] == len(incoming), scanned
        returned, _ = read('hot-return', hot_return)
        if build == 'candidate' or mode == 'uniform':
            assert (scanned['fills'], scanned['scan_bypasses'], scanned['evictions']) == (0, len(incoming), 0), scanned
            assert returned['hits'] == WARM and returned['fills'] == 0, returned
            assert ready['retained_bytes'] == after_scan['retained_bytes'], after_scan
        elif build == 'control':
            skipped = int(mode == 'wide-first')
            assert (scanned['fills'], scanned['scan_bypasses']) == (len(incoming) - skipped, skipped), scanned
            assert returned['hits'] <= 2, returned
        admitted, _ = read('scan-return', reuse)
        if build == 'candidate' or mode == 'uniform':
            assert (admitted['fills'], admitted['scan_bypasses']) == (len(incoming), 0), admitted
        reused, _ = read('scan-reuse', reuse)
        steady, _ = read('scan-steady', reuse)
        assert steady['hits'] == len(incoming), steady
        if mode == 'uniform':
            assert reused['misses'] == HOT - WARM, reused


def run(cli, scratch, rounds, candidate):
    mixed.require_private_runtime()
    mixed.configure('one')
    hot = [mixed.contents('wide-hot', i) for i in range(WARM)]
    hot += [mixed.contents('small-tail', i)[:WIDTH // 2] for i in range(UNEQUAL_TAIL)]
    cold = [mixed.contents('uniform', i) for i in range(UNIFORM)]
    cold += [mixed.contents('variable', i)[:NARROW if i % 2 else WIDTH] for i in range(2 * PAIRS)]
    orders = scans()
    assert {sum(len(cold[i]) for i in order) for order in orders.values()} == {UNIFORM * WIDTH}
    builds = (('control', cli), ('candidate', candidate)) if candidate else (('observed', cli),)
    with tempfile.TemporaryDirectory(prefix='variable-width-scan-', dir=scratch) as root:
        pool = mixed.Pool(cli, Path(root) / 'pool', b's')
        try:
            mixed.seed(pool, hot, cold)
            for i in range(rounds):
                modes = MODES[i:] + MODES[:i]
                for position, mode in enumerate(modes):
                    order = builds if (i + position) % 2 == 0 else builds[::-1]
                    for build, binary in order:
                        pool.cli = binary
                        pool.mount(f'{i}-{mode}-{build}', '--options', 'noatime')
                        try:
                            observe(pool, i, build, mode, hot, cold, orders[mode])
                        finally:
                            pool.export()
            for build, binary in builds:
                pool.cli = binary
                pool.mount(f'verify-{build}', '--read-only')
                try:
                    for kind, bodies in (('hot', hot), ('cold', cold)):
                        for i, body in enumerate(bodies):
                            assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
                finally:
                    pool.export()
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=(len(hot) + len(cold)) * len(builds))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('tidefs', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--rounds', choices=(1, 3), default=3, type=int)
    parser.add_argument('--candidate', type=Path, help='require one shared byte allowance for both widths')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds,
        args.candidate.resolve(strict=True) if args.candidate else None)
