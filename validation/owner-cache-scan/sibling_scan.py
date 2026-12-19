#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a scan on the foreground FUSE receiver and on its sibling."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import random
from subprocess import run
import tempfile
from threading import Barrier
from time import sleep

from warm_timing import HOT, MAX_SCAN, WIDTH, read_pass, scan, summary
from concurrent_warm import cpu_steal, seed
from simultaneous import overlap
from run import mounted


ROLES = ('root', 'child')
MODES = ('same', 'sibling')
PASSES = 9
LIMITS = (32 << 20, 16 << 20)
COUNTERS = ('hits', 'hit_bytes', 'misses', 'scan_bypasses', 'fills', 'refused_fills',
            'evictions', 'sibling_grants', 'fixed_reads_deferred')
COVERAGE = dict(sampled_mounts=2, busy_mounts=0, unavailable_mounts=0, retired_activity_complete=True)


@contextmanager
def mounts(pool, child, phase, ro=False):
    flags = ['--read-only'] if ro else []
    pool.mount(phase, '--options', 'noatime', *flags)
    pool.ctl('filesystem', 'mount', pool.name + '/child', child, *flags)
    assert mounted(child) and child.stat().st_dev != pool.mnt.stat().st_dev
    for path in (pool.mnt, child):
        state = os.statvfs(path).f_flag
        assert bool(state & os.ST_RDONLY) == ro and state & os.ST_NOATIME, path
    yield pool.mnt, child
    for _ in range(10):
        reply = run([pool.cli, 'filesystem', 'unmount', pool.name + '/child'], env=pool.env,
                    capture_output=True, text=True, timeout=5)
        if reply.returncode == 0:
            break
        assert 'live Pool owner busy; retry filesystem unmount' in reply.stderr, reply.stderr
        sleep(.025)
    assert reply.returncode == 0 and not mounted(child), reply.stderr
    pool.export()


def status(pool, *, include_uncharged=False):
    for _ in range(10):
        reply = run([pool.cli, 'pool', 'status', pool.name, '--cache-only', '--json'], env=pool.env,
                    capture_output=True, text=True, timeout=5)
        doc = json.loads(reply.stdout)
        if reply.returncode == 0:
            assert doc['mounted_cache_host_admission'] == 'reserved', doc
            sample = doc['mounted_read_cache']
            if sample['sampling'] == COVERAGE:
                assert (sample['limit_bytes'], sample['dataset_limit_bytes']) == LIMITS, sample
                assert sample['import_id'], sample
                datasets = sample['datasets'].copy()
                if include_uncharged:
                    datasets.extend(dict(row, retained_bytes=0)
                                    for field in ('uncharged_activity', 'uncharged_history') for row in sample[field])
                rows = {0 if int(row['dataset_id'].replace('-', ''), 16) == 0 else 1: row for row in datasets}
                assert len(rows) == len(datasets) == 2, sample
                return sample, rows
        else:
            assert doc.get('kind') == 'owner_busy' and doc.get('retryable') is True, doc
        sleep(.025)
    raise AssertionError(doc)


def delta(before, after, warm, cold):
    baseline, old = before
    sample, current = after
    assert sample['import_id'] == baseline['import_id']
    assert sample['retained_bytes'] == baseline['retained_bytes'] == sum(r['retained_bytes'] for r in old.values())
    changes = {}
    for i in range(2):
        a, b = old[i], current[i]
        assert a['dataset_id'] == b['dataset_id']
        assert a['mount_residency'] == b['mount_residency']
        residency = a['mount_residency']
        assert (residency['whole_files'], residency['windows'], residency['two_chance_bytes']) == (HOT, 0, HOT * WIDTH)
        assert a['retained_bytes'] == b['retained_bytes'] and LIMITS[1] - WIDTH < a['retained_bytes'] <= LIMITS[1]
        expected = dict.fromkeys(COUNTERS, 0)
        if i == warm:
            expected.update(hits=HOT * PASSES, hit_bytes=HOT * PASSES * WIDTH)
        if i == cold:
            expected.update(misses=MAX_SCAN, scan_bypasses=MAX_SCAN, refused_fills=MAX_SCAN)
        observed = {k: b['mount_activity'][k] - a['mount_activity'][k] for k in COUNTERS}
        assert observed == expected, (ROLES[i], expected, observed)
        changes[ROLES[i]] = observed
    assert all(sample['activity'][k] - baseline['activity'][k] == sum(row[k] for row in changes.values()) for k in COUNTERS)
    return changes


def measure(pool, child, bodies, trial, mode, warm_mount):
    cold_mount = warm_mount if mode == 'same' else 1 - warm_mount
    with mounts(pool, child, f'{trial}-{mode}') as roots, ExitStack() as stack:
        # Open the same descriptors in both arms. No opens, closes, or
        # owner status commands enter the timed interval.
        fds = [[stack.enter_context((root / f'entry-{i}').open('rb', buffering=0)).fileno()
                for i in range(HOT + MAX_SCAN)] for root in roots]
        for group in fds:
            for fd in group:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        hot = random.Random(420 + trial).sample(range(HOT), HOT)
        for files, want in zip(fds, bodies):
            read_pass(files, want, hot * 3)
        before = status(pool)
        tasks = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        start = Barrier(2, timeout=10)

        def scan_once():
            start.wait()
            return read_pass(fds[cold_mount], bodies[cold_mount], range(HOT, HOT + MAX_SCAN))

        peer = tasks.submit(scan_once)
        steal0, ticks0 = cpu_steal()['cpu']
        start.wait()
        warm = read_pass(fds[warm_mount], bodies[warm_mount], hot * PASSES)
        cold = peer.result(timeout=60)
        steal1, ticks1 = cpu_steal()['cpu']
        both = overlap(warm, cold)
        assert min(len(both), len(overlap(cold, warm))) >= HOT, (mode, len(both))
        after = status(pool)
        counters = delta(before, after, warm_mount, cold_mount)
        return dict(trial=trial, mode=mode, warm_mount=ROLES[warm_mount], reads=len(warm),
                    scan_reads=len(cold), application=summary(end - start for start, end in warm),
                    overlap_application=summary(end - start for start, end in both), overlapping=len(both),
                    warm_span_ns=warm[-1][1] - warm[0][0], scan_span_ns=cold[-1][1] - cold[0][0],
                    guest_steal_ticks=steal1 - steal0, guest_cpu_ticks=ticks1 - ticks0,
                    charge=after[0]['retained_bytes'], counters=counters)


def main(cli, scratch, rounds, reverse):
    scan.require_private_runtime()
    scan.configure('one')
    size = HOT + MAX_SCAN
    bodies = [[scan.data(mount * size + i) for i in range(size)] for mount in range(2)]
    with tempfile.TemporaryDirectory(prefix='sibling-scan-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = scan.Pool(cli, work / 'pool', b's')
        child = work / 'child'
        child.mkdir()

        def detach():
            if mounted(child):
                run(['umount', '--lazy', '--no-canonicalize', child], check=True, timeout=10)

        stack.callback(pool.close)
        stack.callback(detach)
        pool.seed()
        pool.mount('create-child')
        pool.ctl('dataset', 'create', 'filesystem', pool.name + '/child', '--no-mount')
        pool.export()
        with mounts(pool, child, 'seed-both') as roots:
            for path, want in zip(roots, bodies):
                seed(path, want)
        for trial in range(rounds):
            # With four trials, each foreground mount sees both layout orders.
            warm = (trial + reverse) % 2
            order = MODES[::-1] if bool(trial // 2 % 2) != reverse else MODES
            for mode in order:
                print(json.dumps(measure(pool, child, bodies, trial, mode, warm)), flush=True)
        with mounts(pool, child, 'verify', ro=True) as roots:
            for path, want in zip(roots, bodies):
                for i, body in enumerate(want):
                    assert (path / f'entry-{i}').read_bytes() == body, (path, i)
    print(json.dumps(dict(verified_files=2 * size, pairs=rounds)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reverse)
