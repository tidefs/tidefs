#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Give a formerly hot set and a one-pass replay the same mounted prefix."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import random
import subprocess
import tempfile

from overlap_fixture import BackingReads, CAP, FIELDS, WHOLE, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

COUNTERS = FIELDS + ('miss_requested_bytes', 'sibling_grants')
SUFFIXES = ('resume-a', 'repeat-b')
OBSERVE_IO = ('replay-b', 'continuation-1', 'continuation-2')


def workload(count, seed):
    a, b = ([f'{group}-{i}' for i in range(count)] for group in ('a', 'b'))
    rng = random.Random(seed)
    rng.shuffle(a)
    rng.shuffle(b)
    replay = list(reversed(b)) if seed == 0 else rng.sample(b, count)
    prefix = [(f'prime-a-{i}', a) for i in range(1, 4)]
    prefix += [(f'heat-b-{i}', b) for i in range(1, 5)]
    prefix += [(f'reheat-a-{i}', a) for i in range(1, 5)]
    return prefix + [('replay-b', replay)], rng.sample(a, count), rng.sample(b, count)


def trial(pool, bodies, count, seed, suffix, backing):
    prefix, a, b = workload(count, seed)
    continuation = a if suffix == 'resume-a' else b
    steps = {}
    with ExitStack() as stack:
        readers = {name: open_reader(stack, pool, name) for name in bodies}
        before, _, charge = sample(pool, cache_only=True)
        assert charge == 0
        io = BackingReads(pool, backing, *OBSERVE_IO)
        for label, names in prefix + [(f'continuation-{i}', continuation) for i in (1, 2)]:
            start = io.start(label) if label in OBSERVE_IO else None
            for name in names:
                read(readers[name], bodies[name])
            backing_reads = io.finish(start) if start is not None else {}
            after, resident, charge = sample(pool, cache_only=True)
            delta = {key: after[key] - before[key] for key in COUNTERS}
            assert all(value >= 0 for value in delta.values()), delta
            assert delta['hits'] + delta['misses'] == count and delta['sibling_grants'] == 0, delta
            assert delta['miss_requested_bytes'] == delta['misses'] * WHOLE, delta
            assert resident['windows'] == 0, resident
            if label in ('prime-a-3', 'heat-b-4', 'reheat-a-4'):
                assert delta['hits'] == count and resident['two_chance_bytes'] >= count * WHOLE, (label, delta, resident)
            steps[label] = delta | backing_reads | {'charge': charge, 'residency': resident}
            before = after
    return steps


def run(cli, scratch, backing, reverse):
    require_private_runtime()
    fs = subprocess.check_output(['findmnt', '-T', scratch, '-n', '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == ('tmpfs' if backing == 'tmpfs' else 'ext4'), (fs, backing)
    configure('one')
    counts = (63, 127)
    with tempfile.TemporaryDirectory(prefix='known-set-replay-', dir=scratch) as root:
        for count in counts[::-1] if reverse else counts:
            assert (count * WHOLE < CAP) and (2 * count * WHOLE > CAP) == (count == 127)
            rng = random.Random(217)
            bodies = {f'{group}-{i}': rng.randbytes(WHOLE) for group in ('a', 'b') for i in range(count)}
            pool = Pool(cli, Path(root) / str(count), b'x')
            try:
                with pool.member.open('xb') as member:
                    member.truncate(256 << 20)
                pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
                pool.mount('seed', '--options', 'noatime')
                seed_files(pool, bodies)
                pool.export()
                for seed in (0, 71):
                    suffixes = SUFFIXES[::-1] if (seed != 0) != reverse else SUFFIXES
                    for suffix in suffixes:
                        pool.mount(f'{seed}-{suffix}', '--options', 'noatime')
                        steps = trial(pool, bodies, count, seed, suffix, backing)
                        pool.export()
                        print(json.dumps(dict(files_per_set=count, seed=seed, suffix=suffix,
                                              backing=backing, steps=steps)), flush=True)
                pool.mount('verify', '--read-only')
                for name, body in bodies.items():
                    assert (pool.mnt / name).read_bytes() == body, name
                pool.export()
                print(json.dumps(dict(verified_files=len(bodies))), flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--backing', choices=('tmpfs', 'ext4-cold', 'ext4-warm'), default='tmpfs')
    parser.add_argument('--reverse', action='store_true', help='reverse the size and continuation order')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.backing, args.reverse)
