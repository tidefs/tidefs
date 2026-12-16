#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare two release builds on warm fixed-root reopens."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import random
import tempfile
from time import perf_counter_ns

from cache_lifecycle import scan, status
from concurrent_warm import cpu_steal, seed, tide_mount
from fixed_remount_timing import FILES, PASSES, read, sample, tide_remount, verify
from warm_timing import summary


def measure(paths, bodies, order):
    durations = []
    stolen, ticks = cpu_steal()['cpu']
    start = perf_counter_ns()
    for _ in range(PASSES):
        for i in order:
            begin = perf_counter_ns()
            got = read(paths[i], bodies[i])
            durations.append(perf_counter_ns() - begin)
            assert got == bodies[i], i
    elapsed = perf_counter_ns() - start
    end_stolen, end_ticks = cpu_steal()['cpu']
    return dict(reads=len(durations), elapsed_ns=elapsed, reopen=summary(durations),
                reopens_per_second=1e9 * len(durations) / elapsed,
                guest_cpu_ticks=end_ticks - ticks, guest_steal_ticks=end_stolen - stolen)


def run(control, candidate, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('two')
    bodies = [scan.data(i) for i in range(FILES)]
    arms = ('control', 'candidate')
    with tempfile.TemporaryDirectory(prefix='open-close-paired-', dir=scratch) as root:
        pools = {}
        with ExitStack() as cleanup:
            for name, cli in zip(arms, (control, candidate), strict=True):
                pool = scan.Pool(cli, Path(root) / name, b'w')
                cleanup.callback(pool.close)
                pools[name] = pool
                pool.seed()
                with tide_mount(pool, 'seed-files') as mounted:
                    seed(mounted, bodies)
            with ExitStack() as mounts:
                paths = {}
                identities = set()
                for name, pool in pools.items():
                    mount = mounts.enter_context(tide_remount(pool, 'fixed'))
                    view = status(pool)
                    assert view['mounted_cache_host_admission'] == 'reserved', view
                    identities.add(view['pool_uuid'])
                    paths[name] = [mount / f'entry-{i}' for i in range(FILES)]
                    verify(mount, bodies)
                    verify(mount, bodies)
                assert len(identities) == len(arms)
                for trial in range(rounds):
                    order = list(range(FILES))
                    random.Random(trial).shuffle(order)
                    before = {name: sample(pool) for name, pool in pools.items()}
                    results = {}
                    for name in arms[::1 if trial % 2 == 0 else -1]:
                        results[name] = measure(paths[name], bodies, order)
                    for name, result in results.items():
                        after = sample(pools[name])
                        delta = {key: after[key] - before[name][key] for key in after}
                        assert not any(delta.values()), (name, trial, delta)
                        print(json.dumps(dict(round=trial, carrier=name, activity=delta, **result)), flush=True)
            for pool in pools.values():
                with tide_mount(pool, 'verify', '--read-only') as mounted:
                    verify(mounted, bodies)
    print(json.dumps(dict(verified_files=FILES * len(arms))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('control', 'candidate', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=(1, 8), default=8, type=int)
    args = parser.parse_args()
    assert __debug__
    run(*(p.resolve(strict=True) for p in (args.control, args.candidate, args.scratch)), args.rounds)
