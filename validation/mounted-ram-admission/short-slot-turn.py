#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Distinguish a short repeated whole-file set from a one-pass scan at the slot limit."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
from random import Random
import tempfile

from overlap_fixture import PAGE, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

ANCHORS = 224
TAIL = 32
BURST = 48
TURNS = 4
CASES = ('fit', 'repeat', 'walk', 'switch-fit', 'replay-once')
COUNTERS = ('hits', 'hit_bytes', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes',
            'refused_fills', 'scan_bypasses', 'evictions', 'evicted_bytes', 'slot_expansions',
            'slot_fallbacks', 'file_history_losses', 'sibling_grants')


def files(start, count):
    return list(range(start, start + count))


def exercise(pool, bodies, case, shuffle_seed):
    anchors = files(0, ANCHORS)
    resident_tail = files(ANCHORS, TAIL)
    incoming = ANCHORS + TAIL
    rng = Random(shuffle_seed)
    with ExitStack() as stack:
        fds = [open_reader(stack, pool, f'f-{i}') for i in range(len(bodies))]
        state = sample(pool, cache_only=True)
        assert state[2] == 0, state
        measured = []

        def phase(name, indices, *, permute=False):
            nonlocal state
            order = list(indices)
            if permute and shuffle_seed is not None:
                rng.shuffle(order)
            for i in order:
                read(fds[i], bodies[i])
            after = sample(pool, cache_only=True)
            stats = {key: after[0][key] - state[0][key] for key in COUNTERS}
            assert stats['hits'] + stats['misses'] == len(order), (name, stats)
            assert stats['hit_bytes'] == stats['hits'] * PAGE, (name, stats)
            assert stats['miss_requested_bytes'] == stats['misses'] * PAGE, (name, stats)
            assert stats['fill_bytes'] == stats['fills'] * PAGE and stats['evicted_bytes'] == stats['evictions'] * PAGE, stats
            assert stats['sibling_grants'] == 0, stats
            assert after[1]['windows'] == 0 and after[1]['whole_file_bytes'] == after[1]['whole_files'] * PAGE, after
            measured.append(dict(phase=name, reads=len(order), activity=stats, residency=after[1], retained_bytes=after[2]))
            state = after
            return stats

        one = phase('initial-fill', anchors + resident_tail)
        assert (one['fills'], one['evictions']) == (ANCHORS + TAIL, 0), one
        for i in range(2):
            prime = phase(f'prime-anchors-{i + 1}', anchors, permute=True)
            assert prime['hits'] == ANCHORS, prime
        assert state[1]['two_chance_bytes'] == ANCHORS * PAGE, state
        assert state[1]['zero_chance_bytes'] == TAIL * PAGE, state
        for turn in range(TURNS):
            if case == 'fit':
                order = resident_tail
            elif case == 'repeat':
                order = files(incoming, BURST)
            elif case == 'walk':
                order = files(incoming + turn * BURST, BURST)
            elif case == 'replay-once':
                order = files(incoming + max(0, turn - 1) * BURST, BURST)
            else:
                assert case == 'switch-fit'
                order = files(incoming, TAIL) if turn % 2 == 0 else resident_tail
            burst = phase(f'burst-{turn + 1}', order, permute=True)
            hot = phase(f'anchor-return-{turn + 1}', anchors, permute=True)
            if case == 'fit':
                assert (burst['hits'], hot['hits']) == (TAIL, ANCHORS), (burst, hot)
        return measured


def run(cli, scratch, cases, reversed_order, compare_cli=None):
    require_private_runtime()
    configure('one')
    source = Random(647)
    bodies = [source.randbytes(PAGE) for _ in range(ANCHORS + TAIL + BURST * TURNS)]
    orders = (856, None) if reversed_order else (None, 856)
    with tempfile.TemporaryDirectory(prefix='short-slot-turn-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('seed-slot-turn', '--options', 'noatime')
        seed_files(pool, {f'f-{i}': body for i, body in enumerate(bodies)})
        pool.export()
        for trial, seed in enumerate(orders):
            order = cases[::-1] if (trial + reversed_order) % 2 else cases
            builds = [('base', cli), ('trial', compare_cli)] if compare_cli else [('base', cli)]
            if (trial + reversed_order) % 2:
                builds.reverse()
            for case in order:
                for build, binary in builds:
                    pool.cli = binary
                    pool.mount(f'{trial}-{case}-{build}', '--options', 'noatime')
                    result = exercise(pool, bodies, case, seed)
                    pool.export()
                    print(json.dumps(dict(build=build, case=case, order='linear' if seed is None else 'shuffled', phases=result)), flush=True)
        pool.cli = cli
        pool.mount('verify', '--read-only')
        for i, body in enumerate(bodies):
            assert (pool.mnt / f'f-{i}').read_bytes() == body, i
        pool.export()
    print(json.dumps(dict(read_only_files=len(bodies))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cases', choices=CASES, nargs='+', default=CASES)
    parser.add_argument('--reverse', action='store_true', help='reverse trial, case and build order')
    parser.add_argument('--compare-cli', type=Path, help='pair each case with a second build on the same seeded member')
    args = parser.parse_args()
    assert __debug__ and len(args.cases) == len(set(args.cases))
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.cases, args.reverse,
        args.compare_cli.resolve(strict=True) if args.compare_cli else None)
