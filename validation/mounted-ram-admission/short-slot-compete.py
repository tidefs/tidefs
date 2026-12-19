#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare wider arrivals after short-file reuse at the mounted slot limit."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
from random import Random
import tempfile

from overlap_fixture import PAGE, WHOLE, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

ANCHORS = 224
TAIL = 32
BURST = 48
DEFAULT_ARRIVALS = 3
MAX_ARRIVALS = 6
LAYOUTS = {'roomy': 118, 'compete': 122, 'tight': 123}
COUNTERS = ('hits', 'hit_bytes', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes',
            'refused_fills', 'scan_bypasses', 'scan_bypassed_fill_bytes', 'evictions',
            'evicted_bytes', 'slot_expansions', 'slot_fallbacks', 'sibling_grants')


def keys(prefix, count):
    return [f'{prefix}-{i}' for i in range(count)]


def exercise(pool, bodies, wide_count, seed, arrival_count):
    anchors = keys('wide', wide_count) + keys('small', ANCHORS - wide_count)
    tail = keys('tail', TAIL)
    burst = keys('burst', BURST)
    arrivals = keys('arrival', arrival_count)
    initial_payload = wide_count * WHOLE + (ANCHORS + TAIL - wide_count) * PAGE
    rng = Random(seed)
    with ExitStack() as stack:
        fds = {name: open_reader(stack, pool, name) for name in anchors + tail + burst + arrivals}
        state = sample(pool, cache_only=True)
        assert state[2] == 0, state
        measured = []

        def phase(name, indices, *, permute=False):
            nonlocal state
            order = list(indices)
            if permute and seed is not None:
                rng.shuffle(order)
            for i in order:
                read(fds[i], bodies[i])
            after = sample(pool, cache_only=True)
            stats = {key: after[0][key] - state[0][key] for key in COUNTERS}
            assert stats['hits'] + stats['misses'] == len(order), (name, stats)
            assert stats['hit_bytes'] + stats['miss_requested_bytes'] == sum(len(bodies[i]) for i in order), (name, stats)
            assert stats['sibling_grants'] == 0 and after[1]['windows'] == 0, (name, stats, after[1])
            # Invert the count/byte sum for this fixture's two request widths.
            wide, rest = divmod(stats['miss_requested_bytes'] - stats['misses'] * PAGE, WHOLE - PAGE)
            assert rest == 0 and 0 <= wide <= stats['misses'], stats
            measured.append(dict(phase=name, reads=len(order), wide_misses=wide, activity=stats,
                                 residency=after[1], retained_bytes=after[2]))
            state = after
            return stats

        one = phase('initial-fill', anchors + tail)
        assert (one['fills'], one['fill_bytes'], one['evictions']) == (ANCHORS + TAIL, initial_payload, 0), one
        assert state[1]['whole_files'] == ANCHORS + TAIL and state[1]['whole_file_bytes'] == initial_payload, state
        for i in range(2):
            assert phase(f'prime-{i + 1}', anchors, permute=True)['hits'] == ANCHORS
        assert state[1]['two_chance_bytes'] == initial_payload - TAIL * PAGE, state
        assert state[1]['zero_chance_bytes'] == TAIL * PAGE, state
        for i in range(4):
            phase(f'burst-{i + 1}', burst, permute=True)
            assert phase(f'anchor-{i + 1}', anchors, permute=True)['hits'] == ANCHORS
        for i, entrant in enumerate(arrivals, 1):
            phase(f'arrival-{i}', [entrant])
            phase(f'admit-{i}', [entrant])
            assert phase(f'check-{i}', [entrant])['hits'] == 1, measured[-3:]
        for i in range(2):
            phase(f'anchor-after-{i + 1}', anchors, permute=True)
            phase(f'wide-after-{i + 1}', arrivals)
        phase('small-after', burst, permute=True)
        return measured


def run(stock, trial, scratch, scenarios, reverse, both):
    require_private_runtime()
    configure('one')
    source = Random(647)
    files = keys('wide', max(LAYOUTS.values())) + keys('arrival', DEFAULT_ARRIVALS)
    small = keys('small', ANCHORS - min(LAYOUTS.values())) + keys('tail', TAIL) + keys('burst', BURST)
    bodies = {key: source.randbytes(width) for names, width in ((files, WHOLE), (small, PAGE)) for key in names}
    # Keep the original file order and bytes when extending the workload.
    for i in range(DEFAULT_ARRIVALS, max(count for _, count in scenarios)):
        bodies[f'arrival-{i}'] = source.randbytes(WHOLE)
    with tempfile.TemporaryDirectory(prefix='short-slot-compete-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(stock, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('seed-compete', '--options', 'noatime')
        seed_files(pool, bodies)
        pool.export()
        for round_number, seed in enumerate((856, None) if reverse else (None, 856)):
            order = scenarios[::-1] if round_number % 2 else scenarios
            trial_first = round_number % 2 != 0
            for layout, count in order:
                for pair, trial_starts in enumerate((trial_first, not trial_first) if both else (trial_first,)):
                    builds = [('stock', stock), ('trial', trial)]
                    if trial_starts:
                        builds.reverse()
                    for build, binary in builds:
                        pool.cli = binary
                        pool.mount(f'{round_number}-{layout}-{count}-{pair}-{build}', '--options', 'noatime')
                        phases = exercise(pool, bodies, LAYOUTS[layout], seed, count)
                        pool.export()
                        print(json.dumps(dict(build=build, layout=layout, arrivals=count, first_build=builds[0][0],
                                              order='linear' if seed is None else 'shuffled', phases=phases)), flush=True)
        pool.cli = stock
        pool.mount('verify', '--read-only')
        for name, body in bodies.items():
            assert (pool.mnt / name).read_bytes() == body, name
        pool.export()
    print(json.dumps(dict(read_only_files=len(bodies))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stock_cli', type=Path)
    parser.add_argument('trial_cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--layouts', choices=LAYOUTS, nargs='+', default=tuple(LAYOUTS))
    parser.add_argument('--arrivals', type=int, choices=range(DEFAULT_ARRIVALS, MAX_ARRIVALS + 1),
                        default=DEFAULT_ARRIVALS, help='number of new 128 KiB files')
    parser.add_argument('--extend-roomy', action='store_true', help='also test six arrivals in the roomy layout')
    parser.add_argument('--both-build-orders', action='store_true', help='run both pair orders on one seeded member')
    parser.add_argument('--reverse', action='store_true', help='start with shuffled reads and swap build order per read order')
    args = parser.parse_args()
    assert __debug__ and len(args.layouts) == len(set(args.layouts))
    scenarios = [(layout, args.arrivals) for layout in args.layouts]
    if args.extend_roomy:
        assert 'roomy' in args.layouts and args.arrivals != MAX_ARRIVALS
        scenarios.append(('roomy', MAX_ARRIVALS))
    run(args.stock_cli.resolve(strict=True), args.trial_cli.resolve(strict=True), args.scratch.resolve(strict=True),
        scenarios, args.reverse, args.both_build_orders)
