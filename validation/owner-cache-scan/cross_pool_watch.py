#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure one persistent watch while two mounted Pools serve reads."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from statistics import median
import subprocess as sp
import tempfile
from threading import Barrier
from time import monotonic, sleep

from cache_lifecycle import status
from interleaved import BATCHES, HOT, WIDTH, Pool, advised, configure, contents, require_private_runtime, seed
from simultaneous import HOT_PASSES, check_status, checked_pread, overlap

ARMS = ('idle', 'scan', 'watch-warm', 'watch-scan')


def timings(reads):
    if not reads:
        return None
    ns = sorted(end - begin for begin, end in reads)
    return dict(p50_ns=median(ns), p95_ns=ns[(95 * len(ns) - 1) // 100],
                p99_ns=ns[(99 * len(ns) - 1) // 100])


def collect_watch(data, pool, expected):
    # SIGTERM can race output; only completed JSON lines are observations.
    records = [json.loads(line) for line in data.split(b'\n')[:-1]]
    assert len(records) > 1, data
    rows = []
    prev = (0, 0, 0)
    for row in records:
        cache = row['mounted_read_cache']
        timing = row['cache_watch']
        elapsed, owner_busy, queue_full = (
            timing[key] for key in ('elapsed_ns', 'skipped_owner_busy', 'skipped_queue_full'))
        assert row['pool_name'] == pool.name and row['activity_only'] and row['cache_only'], row
        assert (row['pool_uuid'], cache['import_id']) == expected, row
        assert row['mounted_cache_host_admission'] == 'reserved', row
        assert row['mounted_cache_host_bypass_reason'] is None, row
        assert 0 < timing['poll_ns'] <= elapsed and elapsed > prev[0], row
        assert owner_busy >= prev[1] and queue_full >= prev[2], row
        coverage = cache['sampling']
        assert coverage['sampled_mounts'] + coverage['unavailable_mounts'] == 1, row
        assert coverage['busy_mounts'] == coverage['unavailable_mounts'], row
        assert coverage['retired_activity_complete'], row
        assert (cache['activity'] is None) == bool(coverage['unavailable_mounts']), row
        rows.append(timing | {'complete': cache['activity'] is not None})
        prev = (elapsed, owner_busy, queue_full)
    return rows


def read_pair(warm, cold, readers, order, scan_pool, do_scan):
    start = Barrier(2 if do_scan else 1, timeout=15)

    def read_hot():
        start.wait()
        return [checked_pread(readers[i], warm[i]) for _ in range(HOT_PASSES) for i in order]

    def read_cold():
        start.wait()
        times = []
        for i, body in enumerate(cold):
            with (scan_pool.mnt / f'cold-{i}').open('rb', buffering=0) as reader:
                times.append(checked_pread(advised(reader), body))
        return times

    with ThreadPoolExecutor(max_workers=2) as executor:
        foreground = executor.submit(read_hot)
        scanner = executor.submit(read_cold) if do_scan else None
        return foreground.result(), scanner.result() if scanner else []


def trial(warm_pool, scan_pool, warm, cold, round_no, arm, interval):
    order = list(range(HOT))
    random.Random(420 + round_no).shuffle(order)
    target = {'watch-warm': warm_pool, 'watch-scan': scan_pool}.get(arm)
    pools = (warm_pool, scan_pool)

    def sample():
        reports = [status(pool) for pool in pools]
        identity = [(r['pool_uuid'], r['mounted_read_cache']['import_id']) for r in reports]
        assert identity[0][0] != identity[1][0] and identity[0][1] != identity[1][1], reports
        assert all(pool_id and import_id for pool_id, import_id in identity), reports
        stats = [check_status(r) for r in reports]
        assert all(s is not None for s in stats), reports
        return identity, stats

    with ExitStack() as stack:
        readers = [advised(stack.enter_context((warm_pool.mnt / f'hot-{i}').open('rb', buffering=0)))
                   for i in range(HOT)]
        for _ in range(3):
            for i in order:
                checked_pread(readers[i], warm[i])
        ids, before = sample()
        ready, empty = before
        assert ready['whole_files'] == HOT and ready['two_chance_bytes'] == HOT * WIDTH, ready
        assert ready['retained_bytes'] <= 16 << 20 < ready['retained_bytes'] + WIDTH, ready
        assert not any(empty.values()), empty
        rows = []
        if target is None:
            hot_reads, cold_reads = read_pair(warm, cold, readers, order, scan_pool, arm != 'idle')
        else:
            with tempfile.TemporaryFile() as output:
                cmd = [target.cli, 'pool', 'status', target.name, '--cache-activity-only',
                       '--json', '--watch-ms', str(interval)]
                client = sp.Popen(cmd, env=target.env, stdout=output)
                try:
                    deadline = monotonic() + 10
                    while not os.fstat(output.fileno()).st_size:
                        assert client.poll() is None and monotonic() < deadline, cmd
                        sleep(.005)
                    hot_reads, cold_reads = read_pair(warm, cold, readers, order, scan_pool, True)
                    assert client.poll() is None, client.returncode
                finally:
                    if client.poll() is None:
                        client.terminate()
                    client.wait(timeout=10)
                output.seek(0)
                rows = collect_watch(output.read(), target, ids[pools.index(target)])
        final_ids, after = sample()
    assert final_ids == ids, final_ids
    hot, scanner = after
    for key in ('retained_bytes', 'whole_files', 'windows', 'two_chance_bytes', 'fills', 'evictions',
                'sibling_grants', 'pressure_deferrals', 'pressure_retry_failures'):
        assert hot[key] == ready[key], (key, ready, hot)
    if arm == 'idle':
        assert scanner == empty, scanner
    else:
        assert (scanner['fills'], scanner['evictions']) == (len(cold), len(cold) - HOT), scanner
        assert scanner['whole_files'] == HOT and scanner['windows'] == 0, scanner
        assert HOT * WIDTH <= scanner['retained_bytes'] <= 16 << 20, scanner
    both = overlap(hot_reads, cold_reads)
    assert arm == 'idle' or (len(both) >= HOT and len(overlap(cold_reads, hot_reads)) >= HOT), arm
    print(json.dumps(dict(round=round_no, arm=arm, watch_ms=interval, warm_reads=len(hot_reads),
                          cold_reads=len(cold_reads), overlapping_warm_reads=len(both),
                          warm=timings(hot_reads), warm_overlap=timings(both), scan=timings(cold_reads),
                          warm_hits=hot['hits'] - ready['hits'], warm_hit_bytes=hot['hit_bytes'] - ready['hit_bytes'],
                          warm_charge=hot['retained_bytes'], scan_cache=scanner, watch=rows)), flush=True)


def run(cli, scratch, rounds, interval, reverse):
    require_private_runtime()
    configure('two')
    warm = [contents('hot', i) for i in range(HOT)]
    cold = [contents('cold', i) for i in range(HOT * BATCHES)]
    with tempfile.TemporaryDirectory(prefix='watch-cross-pool-', dir=scratch) as root, ExitStack() as stack:
        hot_pool, scan_pool = (Pool(cli, Path(root) / name, b's') for name in ('hot', 'scan'))
        pools = (hot_pool, scan_pool)
        for pool in pools:
            stack.callback(pool.close)
        seed(hot_pool, warm, [])
        seed(scan_pool, [], cold)
        arms = ARMS[::-1] if reverse else ARMS
        for round_no in range(rounds):
            rotate = round_no % len(arms)
            for arm in arms[rotate:] + arms[:rotate]:
                tag = f'{round_no}-{arm}'
                hot_pool.mount(tag, '--options', 'noatime')
                scan_pool.mount(tag, '--options', 'noatime')
                assert hot_pool.owner.pid != scan_pool.owner.pid
                try:
                    trial(hot_pool, scan_pool, warm, cold, round_no, arm, interval)
                finally:
                    scan_pool.export()
                    hot_pool.export()
        verified = 0
        for pool, kind, bodies in ((hot_pool, 'hot', warm), (scan_pool, 'cold', cold)):
            pool.mount('verify', '--read-only')
            try:
                for i, body in enumerate(bodies):
                    assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
                    verified += 1
            finally:
                pool.export()
        print(json.dumps(dict(verified_files=verified)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 5), default=4)
    parser.add_argument('--watch-ms', type=int, choices=(20, 100), default=20)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.watch_ms, args.reverse)
