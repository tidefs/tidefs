#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare cache-only polling at two live owner-cache occupancies."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import tempfile
from threading import Barrier, Event
from time import perf_counter_ns

from cache_lifecycle import scan, status
from concurrent_warm import cpu_steal, tide_mount
from interleaved import advised
from simultaneous import checked_pread, latency, overlap, status_probe


FULL = 1024
HOT = 32
WIDTH = 8192
PASSES = 24


def contents(i):
    return (i + 1).to_bytes(2, 'little') * (WIDTH // 2)


def snapshot(pool, occupancy):
    report = status(pool)
    cache = report['mounted_read_cache']
    assert report['mounted_cache_host_admission'] == 'reserved', report
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                     retired_activity_complete=True), cache
    charges = cache['retained_bytes']
    residency = cache['residency']
    assert (residency['whole_files'], residency['whole_file_bytes']) == (occupancy, occupancy * WIDTH), cache
    assert charges == occupancy * WIDTH + residency['table_bytes'], cache
    return charges, cache['activity']


def warm(pool, paths, occupancy):
    with ExitStack() as stack:
        fds = [advised(stack.enter_context(path.open('rb', buffering=0))) for path in paths[:occupancy]]
        for _ in range(2):
            for i, reader in enumerate(fds):
                checked_pread(reader, contents(i))
    return snapshot(pool, occupancy)[0]


def measure(pool, readers, bodies, trial, occupancy, polling):
    order = list(range(len(readers)))
    random.Random(trial).shuffle(order)
    gate, done = Barrier(2, timeout=15), Event()

    def poll():
        samples = []
        gate.wait()
        while not done.is_set():
            begin, end, state = status_probe(pool, 'cache-only')
            samples.append((begin, end, state))
            done.wait(max(0, .1 - (perf_counter_ns() - begin) / 1e9))
        return samples

    before_bytes, before = snapshot(pool, occupancy)
    with ThreadPoolExecutor(max_workers=1) as workers:
        poller = workers.submit(poll) if polling else None
        stolen, ticks = cpu_steal()['cpu']
        if poller:
            gate.wait()
        begin = perf_counter_ns()
        try:
            reads = [checked_pread(readers[i], bodies[i]) for _ in range(PASSES) for i in order]
        finally:
            end = perf_counter_ns()
            done.set()
        end_stolen, end_ticks = cpu_steal()['cpu']
        samples = poller.result() if poller else []
    after_bytes, after = snapshot(pool, occupancy)
    count = PASSES * HOT
    delta = {key: after[key] - before[key] for key in ('hits', 'hit_bytes', 'hit_probe_ns', 'misses',
                                                      'fills', 'refused_fills', 'evictions', 'invalidations')}
    assert len(reads) == count and before_bytes == after_bytes
    assert delta['hits'] == count and delta['hit_bytes'] == count * WIDTH, delta
    assert not any(delta[k] for k in ('misses', 'fills', 'refused_fills', 'evictions', 'invalidations')), delta
    samples = [(a, b, state) for a, b, state in samples if a < end and b > begin]
    simultaneous = overlap(reads, [(a, b) for a, b, _ in samples])
    if polling:
        assert len(samples) >= 3 and simultaneous, samples
    print(json.dumps(dict(round=trial, occupied_slots=occupancy, polling=polling, reads=count,
                          retained_bytes=after_bytes, reads_per_second=1e9 * count / (end - begin),
                          warm=latency(reads), activity=delta, warm_overlapping=len(simultaneous),
                          status_counts=Counter(state for _, _, state in samples),
                          status_ns=[(state, b - a) for a, b, state in samples],
                          guest_cpu_ticks=end_ticks - ticks, guest_steal_ticks=end_stolen - stolen)), flush=True)


def run(cli, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('two')
    with tempfile.TemporaryDirectory(prefix='dense-status-poll-', dir=scratch) as root, ExitStack() as cleanup:
        pools = {}
        for occupancy in (HOT, FULL):
            pool = scan.Pool(cli, Path(root) / str(occupancy), b's')
            pools[occupancy] = pool
            cleanup.callback(pool.close)
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                for i in range(occupancy):
                    assert (mounted / f'entry-{i}').write_bytes(contents(i)) == WIDTH
        with ExitStack() as mounts:
            readers = {}
            for occupancy, pool in pools.items():
                point = mounts.enter_context(tide_mount(pool, 'sample'))
                paths = [point / f'entry-{i}' for i in range(occupancy)]
                warm(pool, paths, occupancy)
                readers[occupancy] = [advised(mounts.enter_context(path.open('rb', buffering=0))) for path in paths[:HOT]]
            bodies = [contents(i) for i in range(HOT)]
            for trial in range(rounds):
                occupancies = (HOT, FULL) if trial % 2 == 0 else (FULL, HOT)
                for occupancy in occupancies:
                    pool = pools[occupancy]
                    for polling in ((False, True) if trial < 2 else (True, False)):
                        measure(pool, readers[occupancy], bodies, trial, occupancy, polling)
        for occupancy, pool in pools.items():
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                for i in range(occupancy):
                    assert (mounted / f'entry-{i}').read_bytes() == contents(i), i
    print(json.dumps(dict(verified_files=HOT + FULL)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
