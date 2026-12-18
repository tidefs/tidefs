#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Time warm open/read/close after remounting an imported read-only pool."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import random
import secrets
import subprocess as sp
import tempfile
from time import perf_counter_ns

from cache_lifecycle import scan, status, unmount
from concurrent_warm import cpu_steal, seed, tide_mount
from warm_timing import summary

ARMS = ('previous', 'fixed', 'openzfs')
FILES = 32
PASSES = 4


@contextmanager
def tide_remount(pool, label):
    with tide_mount(pool, label, '--read-only'):
        uuid = status(pool)['pool_uuid']
        unmount(pool, pool.name + '/root')
        pool.ctl('fs', 'mount', pool.name + '/root', pool.mnt, '--read-only')
        assert uuid == status(pool)['pool_uuid']
        yield pool.mnt


@contextmanager
def zfs_remount(name, member, mount):
    scan.zpool('import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', name)
    try:
        zfs('unmount', name)
        zfs('mount', name)
        yield mount
    finally:
        try:
            if os.path.ismount(mount):
                zfs('unmount', name)
        finally:
            scan.zpool('export', name)


def zfs(*args):
    sp.run(['zfs', *args], check=True, timeout=30)


def read(path, body):
    with path.open('rb', buffering=0) as reader:
        return reader.read(len(body))


def verify(mount, bodies):
    for i, body in enumerate(bodies):
        assert (mount / f'entry-{i}').read_bytes() == body, (mount, i)


def sample(pool):
    cache = status(pool)['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                     retired_activity_complete=True), cache
    act = cache['activity']
    return {k: act[k] for k in ('hits', 'misses', 'fills', 'hit_bytes')}


def measure(mount, bodies, trial, arm, pool):
    assert os.statvfs(mount).f_flag & os.ST_RDONLY, mount
    paths = [mount / f'entry-{i}' for i in range(len(bodies))]
    order = list(range(len(paths)))
    random.Random(trial).shuffle(order)
    for _ in range(2):
        for i in order:
            assert read(paths[i], bodies[i]) == bodies[i], (arm, i)
    stats = (lambda: sample(pool)) if pool is not None else scan.arc_stats
    before = stats()
    stolen, ticks = cpu_steal()['cpu']
    durations = []
    begin = perf_counter_ns()
    for _ in range(PASSES):
        for i in order:
            start = perf_counter_ns()
            got = read(paths[i], bodies[i])
            durations.append(perf_counter_ns() - start)
            assert got == bodies[i], (arm, i)
    elapsed = perf_counter_ns() - begin
    end_stolen, end_ticks = cpu_steal()['cpu']
    after = stats()
    if pool is not None:
        delta = {key: after[key] - before[key] for key in after}
        requests = delta['hits'] + delta['misses']
        assert requests == (len(durations) if arm == 'previous' else 0), (arm, delta)
    else:
        delta = {key: after[key] - before[key] for key in after if key.startswith(('demand_data_', 'prefetch_data_'))}
        assert delta['demand_data_misses'] == 0, delta
    print(json.dumps(dict(round=trial, carrier=arm, reads=len(durations), elapsed_ns=elapsed,
                          reopens_per_second=1e9 * len(durations) / elapsed,
                          reopen=summary(durations), activity=delta,
                          guest_cpu_ticks=end_ticks - ticks, guest_steal_ticks=end_stolen - stolen)), flush=True)


def run(previous, fixed, scratch, rounds):
    scan.require_private_runtime()
    assert not scan.zpool('list', '-Ho', 'name'), 'expected no imported ZFS pools'
    scan.configure('one')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='fixed-remount-timing-', dir=scratch) as root, ExitStack() as cleanup:
        root = Path(root)
        pools = {arm: scan.Pool(cli, root / arm, b'w') for arm, cli in (('previous', previous), ('fixed', fixed))}
        for pool in pools.values():
            cleanup.callback(pool.close)
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
        name = 'qfr' + secrets.token_hex(4)
        member, mount = root / 'zfs.member', root / 'zfs.mount'
        mount.mkdir()
        with member.open('xb') as f:
            f.truncate(256 << 20)
        scan.zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mount, '-O', 'atime=off',
                   '-O', 'compression=off', '-O', 'checksum=blake3', name, member)
        try:
            seed(mount, bodies)
        finally:
            scan.zpool('export', name)
        for trial in range(rounds):
            arms = ARMS if trial < 3 else tuple(reversed(ARMS))
            shift = trial % len(arms)
            for arm in arms[shift:] + arms[:shift]:
                pool = pools.get(arm)
                mount_context = tide_remount(pool, f'trial-{trial}') if pool is not None else zfs_remount(name, member, mount)
                with mount_context as point:
                    measure(point, bodies, trial, arm, pool)
        for pool in pools.values():
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                verify(mounted, bodies)
        with zfs_remount(name, member, mount) as mounted:
            verify(mounted, bodies)
    assert not scan.zpool('list', '-Ho', 'name')
    print(json.dumps(dict(verified_files=FILES * len(ARMS))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('previous', 'fixed', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=(1, 6), default=6, type=int)
    args = parser.parse_args()
    assert __debug__
    run(*(p.resolve(strict=True) for p in (args.previous, args.fixed, args.scratch)), args.rounds)
