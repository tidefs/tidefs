#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure warm owner reads between one-pass scan batches on one or two Pools."""

import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import random
from statistics import median
import subprocess as sp
import sys
import tempfile
from time import perf_counter_ns

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

WIDTH = 128 << 10
HOT = 127
# Cross the current 1,024-observation scan history epoch.
BATCHES = 9
MODES = ('idle', 'same-pool', 'other-pool')
KEYS = ('hits', 'misses', 'fills', 'refused_fills', 'scan_bypasses', 'evictions',
        'sibling_grants', 'pressure_deferrals', 'pressure_retry_failures')


def contents(kind, index):
    return hashlib.shake_256(f'tidefs-interleaved-scan:{kind}:{index}'.encode()).digest(WIDTH)


def seed(pool, hot, cold):
    with pool.member.open('xb') as f:
        f.truncate(1 << 30)
    pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
    pool.mount('seed', '--options', 'noatime')
    try:
        for kind, bodies in (('hot', hot), ('cold', cold)):
            for i, body in enumerate(bodies):
                with (pool.mnt / f'{kind}-{i}').open('xb', buffering=0) as writer:
                    assert writer.write(body) == len(body)
        sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
    finally:
        pool.export()


def sample(pool):
    status = pool.status()
    assert status['mounted_cache_host_admission'] == 'reserved', status
    r = status['mounted_read_cache']
    coverage = dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True)
    assert r['sampling'] == coverage, r
    assert (r['limit_bytes'], r['dataset_limit_bytes']) == (32 << 20, 16 << 20), r
    if r['datasets']:
        [ds] = r['datasets']
        assert ds['mount_activity'] == r['activity'] and ds['mount_residency'] == r['residency'], r
    else:
        assert r['retained_bytes'] == 0, r
    return {k: r['activity'][k] for k in KEYS} | dict(retained_bytes=r['retained_bytes'],
        whole_files=r['residency']['whole_files'], windows=r['residency']['windows'])


def delta(after, before):
    result = {k: after[k] - before[k] for k in KEYS}
    assert all(n >= 0 for n in result.values()), (before, after)
    return result


def pread(reader, body):
    fd = reader.fileno()
    os.posix_fadvise(fd, 0, len(body), os.POSIX_FADV_DONTNEED)
    start = perf_counter_ns()
    got = os.pread(fd, len(body), 0)
    took = perf_counter_ns() - start
    assert got == body, (reader.name, len(got))
    return took


def advised(reader):
    os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
    return reader


def measure(a, b, mode, hot, cold, trial):
    order = list(range(HOT))
    random.Random(420 + trial).shuffle(order)
    with ExitStack() as stack:
        readers = [advised(stack.enter_context((a.mnt / f'hot-{i}').open('rb', buffering=0))) for i in range(HOT)]
        assert sample(a)['retained_bytes'] == sample(b)['retained_bytes'] == 0
        for _ in range(3):
            for i in order:
                pread(readers[i], hot[i])
        ready, peer = sample(a), sample(b)
        assert (ready['whole_files'], ready['windows'], ready['hits'], ready['fills']) == (HOT, 0, 2 * HOT, HOT), ready
        assert ready['retained_bytes'] <= 16 << 20 < ready['retained_bytes'] + WIDTH, ready
        assert not any(peer.values()), peer
        scanner = a if mode == 'same-pool' else b
        for batch in range(BATCHES):
            before_a, before_b = sample(a), sample(b)
            if mode != 'idle':
                for i in range(batch * HOT, (batch + 1) * HOT):
                    with (scanner.mnt / f'cold-{i}').open('rb', buffering=0) as reader:
                        pread(advised(reader), cold[i])
            scanned_a, scanned_b = sample(a), sample(b)
            scan = delta(scanned_a if scanner is a else scanned_b, before_a if scanner is a else before_b)
            assert scan['hits'] == 0 and scan['misses'] == (0 if mode == 'idle' else HOT), scan
            if mode == 'idle':
                assert scanned_a == before_a and scanned_b == before_b
            elif mode == 'same-pool':
                assert scanned_b == before_b
            else:
                assert scanned_a == before_a
            times = sorted(pread(readers[i], hot[i]) for i in order)
            final = sample(a)
            hot_activity = delta(final, scanned_a)
            assert hot_activity['hits'] + hot_activity['misses'] == HOT, hot_activity
            assert sample(b) == scanned_b
            if mode != 'same-pool':
                assert hot_activity['hits'] == HOT and final['retained_bytes'] == ready['retained_bytes'], final
            print(json.dumps(dict(trial=trial, mode=mode, batch=batch, scan=scan, hot=hot_activity,
                hot_p50_ns=median(times), hot_p95_ns=times[(95 * HOT - 1) // 100],
                hot_retained_bytes=final['retained_bytes'], other_retained_bytes=scanned_b['retained_bytes'])), flush=True)


def run(cli, scratch, rounds):
    require_private_runtime()
    configure('two')
    hot = [contents('hot', i) for i in range(HOT)]
    cold = [contents('cold', i) for i in range(HOT * BATCHES)]
    with tempfile.TemporaryDirectory(prefix='interleaved-scan-', dir=scratch) as root, ExitStack() as cleanup:
        a, b = [Pool(cli, Path(root) / name, b's') for name in ('hot', 'peer')]
        for pool in (a, b):
            cleanup.callback(pool.close)
        for pool, bodies in ((a, hot), (b, [])):
            print(f'Seeding {pool.row.name} Pool', file=sys.stderr, flush=True)
            seed(pool, bodies, cold)
        verified = 0
        for trial in range(rounds):
            rotation = trial % len(MODES)
            for mode in MODES[rotation:] + MODES[:rotation]:
                tag = f'{trial}-{mode}'
                a.mount(tag, '--options', 'noatime')
                b.mount(tag, '--options', 'noatime')
                try:
                    measure(a, b, mode, hot, cold, trial)
                finally:
                    b.export()
                    a.export()
                a.mount(tag + '-verify', '--read-only')
                try:
                    for i, body in enumerate(hot):
                        assert (a.mnt / f'hot-{i}').read_bytes() == body
                        verified += 1
                finally:
                    a.export()
        print(json.dumps(dict(verified_hot_files=verified)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 7), default=6)
    args = parser.parse_args()
    assert __debug__ and sys.platform == 'linux' and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
