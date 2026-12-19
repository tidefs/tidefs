#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare activity-only and cache-only polls on the same dense mounted cache."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
from threading import Barrier, Event
from time import perf_counter_ns

from cache_lifecycle import scan, status
from concurrent_warm import cpu_steal, tide_mount
from dense_status_poll import FULL, HOT, WIDTH, contents, snapshot, warm
from interleaved import advised
from simultaneous import checked_pread, latency, overlap


def poll(pool, activity_only, identity, done, start_gate):
    mode = '--cache-activity-only' if activity_only else '--cache-only'
    args = [pool.cli, 'pool', 'status', pool.name, mode, '--json']
    samples = []
    start_gate.wait()
    while not done.is_set():
        start = perf_counter_ns()
        cmd = sp.run(args, env=pool.env, capture_output=True, timeout=5)
        end = perf_counter_ns()
        row = json.loads(cmd.stdout)
        if cmd.returncode:
            assert row.get('kind') == 'owner_busy' and row.get('retryable') is True, row
            state = 'busy'
        else:
            assert row['cache_only'] is True and row.get('activity_only', False) == activity_only, row
            cache = row['mounted_read_cache']
            assert (row['pool_uuid'], cache['import_id']) == identity, row
            coverage = cache['sampling']
            assert coverage['sampled_mounts'] + coverage['unavailable_mounts'] == 1, coverage
            assert coverage['retired_activity_complete'], coverage
            state = 'complete' if coverage['sampled_mounts'] else 'partial'
            assert (cache['activity'] is not None) == (state == 'complete'), cache
            if activity_only:
                assert set(cache) == {'activity', 'import_id', 'sampling', 'retired_activity'}, cache
        samples.append((start, end, state, len(cmd.stdout)))
        done.wait(max(0, .1 - (perf_counter_ns() - start) / 1e9))
    return samples


def measure(pool, readers, bodies, identity, trial, mode):
    before_bytes, before = snapshot(pool, FULL)
    gate, done = Barrier(2, timeout=15), Event()
    with ThreadPoolExecutor(max_workers=1) as executor:
        poller = executor.submit(poll, pool, mode, identity, done, gate)
        stolen, ticks = cpu_steal()['cpu']
        gate.wait()
        begin = perf_counter_ns()
        try:
            times = [checked_pread(reader, body) for _ in range(16)
                     for reader, body in zip(readers, bodies)]
        finally:
            end = perf_counter_ns()
            done.set()
        last_stolen, last_ticks = cpu_steal()['cpu']
        samples = [s for s in poller.result() if s[0] < end and s[1] > begin]
    after_bytes, after = snapshot(pool, FULL)
    assert before_bytes == after_bytes
    delta = {key: after[key] - before[key] for key in ('hits', 'hit_bytes', 'misses', 'fills',
                                                      'evictions', 'invalidations')}
    assert delta == dict(hits=len(times), hit_bytes=len(times) * WIDTH,
                         misses=0, fills=0, evictions=0, invalidations=0), delta
    overlaps = overlap(times, [(a, b) for a, b, _, _ in samples])
    assert len(samples) >= 3 and overlaps, samples
    print(json.dumps(dict(round=trial, activity_only=mode, reads=len(times),
                          warm=latency(times), overlap=len(overlaps),
                          status_counts=Counter(state for _, _, state, _ in samples),
                          status=[(state, b - a, width) for a, b, state, width in samples],
                          cpu_ticks=last_ticks-ticks, steal_ticks=last_stolen-stolen)), flush=True)


def run(cli, member, name, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='cache-activity-poll-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        pool.name = name
        shutil.copyfile(member, pool.member)
        try:
            with tide_mount(pool, 'measure', '--read-only') as mounted, ExitStack() as stack:
                paths = [mounted / f'entry-{i}' for i in range(FULL)]
                warm(pool, paths, FULL)
                base = status(pool)
                count = status(pool, activity_only=True)
                assert count['pool_uuid'] == base['pool_uuid']
                cache = base['mounted_read_cache']
                assert count['mounted_read_cache'] == {key: cache[key] for key in
                                                       ('import_id', 'sampling', 'activity', 'retired_activity')}
                identity = (base['pool_uuid'], cache['import_id'])
                readers = [advised(stack.enter_context(path.open('rb', buffering=0))) for path in paths[:HOT]]
                bodies = [contents(i) for i in range(HOT)]
                for trial in range(rounds):
                    for mode in ((False, True) if trial % 2 == 0 else (True, False)):
                        measure(pool, readers, bodies, identity, trial, mode)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                for i in range(FULL):
                    assert (mounted / f'entry-{i}').read_bytes() == contents(i), i
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=FULL)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('tidefs', 'member', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--pool', required=True, help='name of the exported Pool on MEMBER')
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.member.resolve(strict=True), args.pool,
        args.scratch.resolve(strict=True), args.rounds)
