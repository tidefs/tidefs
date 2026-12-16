#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Join foreground owner-cache READ waits with live status snapshot holds."""

import argparse
from bisect import bisect_right
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
from pathlib import Path
import random
import re
import shutil
import tempfile
from threading import Barrier, Event
from time import get_clock_info, monotonic_ns

from concurrent_warm import cpu_steal, tide_mount
from dense_status_poll import FULL, HOT, WIDTH, contents, scan, snapshot, warm
from interleaved import advised
from simultaneous import checked_pread, status_probe
from warm_timing import summary

MARKER = re.compile(rb'^tidefs-cache-(read-wait|status-hold) (\d+) (\d+)$', re.MULTILINE)


def intervals(log, start, end):
    groups = {b'read-wait': [], b'status-hold': []}
    for key, a, b in MARKER.findall(log):
        a, b = int(a), int(b)
        assert 0 < a <= b, (key, a, b)
        if a < end and b > start:
            groups[key].append((a, b))
    for group in groups.values():
        group.sort()
        assert all(a[1] <= b[0] for a, b in zip(group, group[1:])), group
    return groups[b'read-wait'], groups[b'status-hold']


def intersect(waits, holds):
    ends = [b for _, b in holds]
    for a, b in waits:
        i = bisect_right(ends, a)
        overlap = 0
        while i < len(holds) and holds[i][0] < b:
            left, right = holds[i]
            overlap += max(0, min(b, right) - max(a, left))
            i += 1
        yield overlap


def measure(pool, log, readers, bodies, trial, polling):
    order = list(range(HOT))
    random.Random(trial).shuffle(order)
    gate, done = Barrier(2, timeout=15), Event()

    def poll():
        gate.wait()
        result = []
        while not done.is_set():
            a, b, state = status_probe(pool, 'cache-only')
            result.append((a, b, state))
            done.wait(max(0, .1 - (monotonic_ns() - a) / 1e9))
        return result

    charge, before = snapshot(pool, FULL)
    log.seek(0, 2)
    with ThreadPoolExecutor(max_workers=1) as workers:
        poller = workers.submit(poll) if polling else None
        stolen, ticks = cpu_steal()['cpu']
        if poller:
            gate.wait()
        start = monotonic_ns()
        try:
            reads = [checked_pread(readers[i], bodies[i]) for _ in range(64) for i in order]
        finally:
            end = monotonic_ns()
            done.set()
        end_stolen, end_ticks = cpu_steal()['cpu']
        polls = poller.result() if poller else []
    waits, holds = intervals(log.read(), start, end)
    assert len(waits) == len(reads) == HOT * 64, (len(waits), len(reads))
    for (a, b), (start_read, end_read) in zip(waits, reads):
        assert start_read <= a <= b <= end_read, (a, b, start_read, end_read)
    for a, b in holds:
        # The governor can refuse a query after its cache sample succeeded.
        assert any(p <= a <= b <= q for p, q, _ in polls), (a, b, polls)
    if polling:
        assert len(holds) >= 3, polls
    else:
        assert not holds
    after_charge, after = snapshot(pool, FULL)
    assert charge == after_charge
    delta = {key: after[key] - before[key] for key in ('hits', 'hit_bytes', 'misses', 'fills', 'refused_fills',
                                                      'evictions', 'invalidations')}
    assert delta.pop('hits') == len(reads) and delta.pop('hit_bytes') == len(reads) * WIDTH, delta
    assert not any(delta.values()), delta
    overlap = [ns for ns in intersect(waits, holds) if ns]
    times = [b - a for a, b in waits]
    print(json.dumps(dict(round=trial, polling=polling, reads=len(reads), charge=charge,
                          wait=summary(times), wait_max_ns=max(times), waits_ge_100us=sum(ns >= 100_000 for ns in times),
                          holds=len(holds), intersected_ns=overlap,
                          status_results=[state for _, _, state in polls],
                          guest_cpu_ticks=end_ticks - ticks, guest_steal_ticks=end_stolen - stolen)), flush=True)


def run(cli, member, name, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='cache-sample-reader-wait-', dir=scratch) as root, ExitStack() as stack:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.name = name
        shutil.copyfile(member, pool.member)
        with tide_mount(pool, 'measure', '--read-only') as mounted, ExitStack() as active:
            paths = [mounted / f'entry-{i}' for i in range(FULL)]
            warm(pool, paths, FULL)
            log = active.enter_context((pool.row / 'measure.log').open('rb'))
            readers = [advised(active.enter_context(path.open('rb', buffering=0))) for path in paths[:HOT]]
            bodies = [contents(i) for i in range(HOT)]
            for trial in range(rounds):
                for polling in ((False, True) if trial % 2 == 0 else (True, False)):
                    measure(pool, log, readers, bodies, trial, polling)
        with tide_mount(pool, 'verify', '--read-only') as mounted:
            for i in range(FULL):
                assert (mounted / f'entry-{i}').read_bytes() == contents(i), i
    print(json.dumps(dict(verified_files=FULL)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'member', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--pool', required=True, help='name of the exported Pool on MEMBER')
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__
    assert get_clock_info('perf_counter').implementation == get_clock_info('monotonic').implementation == (
        'clock_gettime(CLOCK_MONOTONIC)')
    run(args.tidefs.resolve(strict=True), args.member.resolve(strict=True), args.pool,
        args.scratch.resolve(strict=True), args.rounds)
