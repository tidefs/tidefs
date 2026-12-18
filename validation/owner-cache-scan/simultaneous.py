#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure warm buffered reads during a simultaneous one-pass scan."""

import argparse
from bisect import bisect_right
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from statistics import median
import subprocess as sp
import sys
import tempfile
from threading import Barrier, Event
from time import perf_counter_ns

from interleaved import (BATCHES, HOT, KEYS, MODES, WIDTH, Pool, advised, configure,
                         contents, require_private_runtime, seed)

HOT_PASSES = 3 * BATCHES
COUNTERS = (*KEYS, 'hit_bytes', 'fill_bytes', 'evicted_bytes')


def check_status(status):
    assert status['mounted_cache_host_admission'] == 'reserved', status
    cache = status['mounted_read_cache']
    assert (cache['limit_bytes'], cache['dataset_limit_bytes']) == (32 << 20, 16 << 20), cache
    coverage = cache['sampling']
    assert coverage['busy_mounts'] == coverage['unavailable_mounts'], coverage
    assert coverage['sampled_mounts'] + coverage['unavailable_mounts'] == 1, coverage
    if coverage != dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True):
        assert all(cache[key] is None for key in ('activity', 'residency', 'history')), cache
        return None
    if cache['datasets']:
        [ds] = cache['datasets']
        assert ds['mount_activity'] == cache['activity'], cache
        assert ds['mount_residency'] == cache['residency'], cache
    else:
        assert cache['retained_bytes'] == 0, cache
    return {key: cache['activity'][key] for key in COUNTERS} | {
        'retained_bytes': cache['retained_bytes'], 'whole_files': cache['residency']['whole_files'],
        'windows': cache['residency']['windows'], 'two_chance_bytes': cache['residency']['two_chance_bytes'],
    }


def status_probe(pool, query):
    args = [pool.cli, 'pool', 'status', pool.name, '--json']
    if query == 'cache-only':
        args.append('--cache-only')
    start = perf_counter_ns()
    p = sp.run(args, env=pool.env,
               text=True, capture_output=True, timeout=5)
    end = perf_counter_ns()
    status = json.loads(p.stdout)
    if p.returncode != 0:
        assert status.get('kind') == 'owner_busy' and status.get('retryable') is True, status
        result = 'busy'
    else:
        assert status.get('cache_only', False) == (query == 'cache-only'), status
        result = 'complete' if check_status(status) is not None else 'partial'
    return start, end, result


def checked_pread(reader, body, *, discard=True):
    fd = reader.fileno()
    if discard:
        os.posix_fadvise(fd, 0, len(body), os.POSIX_FADV_DONTNEED)
    start = perf_counter_ns()
    got = os.pread(fd, len(body), 0)
    end = perf_counter_ns()
    assert got == body, (reader.name, len(got))
    return start, end


def overlap(reads, other):
    # Each worker has at most one pread in flight. Find the first other
    # read ending after this one starts, and check its start as well.
    ends = [end for _, end in other]
    result = []
    for start, end in reads:
        pos = bisect_right(ends, start)
        if pos < len(other) and other[pos][0] < end:
            result.append((start, end))
    return result


def latency(reads):
    if not reads:
        return None
    ns = sorted(end - start for start, end in reads)
    return dict(p50_ns=median(ns), p95_ns=ns[(95 * len(ns) - 1) // 100])


def measure(a, b, mode, hot, cold, trial, compare_status):
    order = list(range(HOT))
    random.Random(420 + trial).shuffle(order)
    scanner = a if mode == 'same-pool' else b
    start = Barrier(3 if mode == 'idle' else 4, timeout=30)
    done = Event()

    def read_hot(readers):
        start.wait()
        return [checked_pread(readers[i], hot[i]) for _ in range(HOT_PASSES) for i in order]

    def read_cold():
        start.wait()
        times = []
        for i, body in enumerate(cold):
            with (scanner.mnt / f'cold-{i}').open('rb', buffering=0) as reader:
                times.append(checked_pread(advised(reader), body))
        return times

    def observe_status():
        start.wait()
        samples = []
        reverse = bool(trial % 2)
        while not done.is_set():
            queries = ('cache-only', 'full') if reverse else ('full', 'cache-only')
            for name, pool in (('hot', a), ('peer', b)):
                for query in queries if compare_status else ('full',):
                    samples.append((name, query, *status_probe(pool, query)))
            reverse = not reverse
            done.wait(.1)
        return samples

    with ExitStack() as stack:
        readers = [advised(stack.enter_context((a.mnt / f'hot-{i}').open('rb', buffering=0))) for i in range(HOT)]
        assert check_status(a.status())['retained_bytes'] == 0
        for _ in range(3):
            for i in order:
                checked_pread(readers[i], hot[i])
        before = [check_status(pool.status()) for pool in (a, b)]
        ready, peer = before
        assert (ready['whole_files'], ready['windows'], ready['two_chance_bytes']) == (HOT, 0, HOT * WIDTH), ready
        assert ready['retained_bytes'] <= 16 << 20 < ready['retained_bytes'] + WIDTH, ready
        assert not any(peer.values()), peer

        with ThreadPoolExecutor(max_workers=3) as executor:
            reader = executor.submit(read_hot, readers)
            scan = None if mode == 'idle' else executor.submit(read_cold)
            observer = executor.submit(observe_status)
            try:
                start.wait()
                warm_reads = reader.result()
                scan_reads = [] if scan is None else scan.result()
            finally:
                done.set()
            observations = observer.result()
        after = [check_status(pool.status()) for pool in (a, b)]
        assert all(row is not None for row in after), after
        if compare_status:
            for pool, expected in zip((a, b), after):
                cache_only = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json'))
                assert cache_only['cache_only'] is True and cache_only['pool_name'] == pool.name, cache_only
                assert check_status(cache_only) == expected, cache_only
                assert not any(key in cache_only for key in ('statfs', 'mounted_inode_cache')), cache_only

    both = overlap(warm_reads, scan_reads)
    # An interval overlap is measured, not inferred from thread starts.
    assert mode == 'idle' or (len(both) >= HOT and len(overlap(scan_reads, warm_reads)) >= HOT), mode
    for name in ('hot', 'peer'):
        assert any(row[0] == name and row[4] == 'complete' for row in observations), observations
    activity = [{key: new[key] - old[key] for key in COUNTERS} for old, new in zip(before, after)]
    assert all(value >= 0 for row in activity for value in row.values()), activity
    if mode != 'other-pool':
        assert before[1] == after[1], after
    print(json.dumps(dict(trial=trial, mode=mode, warm_reads=len(warm_reads), scan_reads=len(scan_reads),
        warm=latency(warm_reads), scan=latency(scan_reads),
        warm_overlapping=len(both), scan_overlapping=len(overlap(scan_reads, warm_reads)),
        warm_overlap=latency(both), hot_activity=activity[0], peer_activity=activity[1],
        hot_retained_bytes=after[0]['retained_bytes'], peer_retained_bytes=after[1]['retained_bytes'],
        status=[dict(pool=name, query=query, state=state, ns=end - begin,
            during=bool(overlap([(begin, end)], warm_reads) or overlap([(begin, end)], scan_reads)))
            for name, query, begin, end, state in observations])), flush=True)


def run(cli, scratch, rounds, compare_status):
    require_private_runtime()
    configure('two')
    hot = [contents('hot', i) for i in range(HOT)]
    cold = [contents('cold', i) for i in range(HOT * BATCHES)]
    with tempfile.TemporaryDirectory(prefix='concurrent-scan-', dir=scratch) as root, ExitStack() as cleanup:
        a, b = [Pool(cli, Path(root) / name, b's') for name in ('hot', 'peer')]
        for pool in (a, b):
            cleanup.callback(pool.close)
        for pool, bodies in ((a, hot), (b, [])):
            print(f'Seeding {pool.row.name} Pool', file=sys.stderr, flush=True)
            seed(pool, bodies, cold)
        for trial in range(rounds):
            rotation = trial % len(MODES)
            for mode in MODES[rotation:] + MODES[:rotation]:
                tag = f'{trial}-{mode}'
                a.mount(tag, '--options', 'noatime')
                b.mount(tag, '--options', 'noatime')
                try:
                    measure(a, b, mode, hot, cold, trial, compare_status)
                finally:
                    b.export()
                    a.export()
        verified = 0
        for pool, bodies in ((a, hot), (b, [])):
            pool.mount('verify', '--read-only')
            try:
                for kind, group in (('hot', bodies), ('cold', cold)):
                    for i, body in enumerate(group):
                        assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
                        verified += 1
            finally:
                pool.export()
        print(json.dumps(dict(verified_files=verified)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 7), default=6)
    parser.add_argument('--compare-status', action='store_true',
                        help='alternate cache-only and full status on each Pool')
    args = parser.parse_args()
    assert __debug__ and sys.platform == 'linux' and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.compare_status)
