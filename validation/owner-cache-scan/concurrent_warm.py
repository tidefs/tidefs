#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare concurrent warm reads on disposable TideFS and OpenZFS mounts."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import random
from statistics import median
import subprocess as sp
import tempfile
from threading import Barrier
from time import monotonic_ns

from warm_timing import scan

FILES = 124
WIDTH = scan.WIDTH
ARMS = (('tidefs', 1), ('openzfs', 1), ('tidefs', 4), ('openzfs', 4))


def seed(root, bodies):
    for i, body in enumerate(bodies):
        assert (root / f'entry-{i}').write_bytes(body) == WIDTH
    sp.run(['sync', '-f', root], check=True, timeout=120)


@contextmanager
def tide_mount(pool, phase, *options):
    pool.mount(phase, '--options', 'noatime', *options)
    try:
        yield pool.mnt
    finally:
        pool.export()


@contextmanager
def zfs_mount(name, member, *options):
    scan.zpool('import', '-d', member, '-o', 'cachefile=none', *options, name)
    try:
        yield
    finally:
        scan.zpool('export', name)


def tide_stats(pool):
    result = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json'))
    assert result['cache_only'] and result['mounted_cache_host_admission'] == 'reserved', result
    cache = result['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, retired_activity_complete=True), cache
    keys = ('hits', 'hit_bytes', 'misses', 'fills', 'refused_fills', 'evictions', 'hit_probe_ns')
    return {k:cache['activity'][k] for k in keys} | {'retained_bytes':cache['retained_bytes']}


def read(fd, expected):
    os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
    start = monotonic_ns()
    body = os.pread(fd, WIDTH, 0)
    took = monotonic_ns() - start
    assert body == expected, (fd, len(body), len(expected))
    return took


def cpu_steal():
    # The first four fields after idle are iowait, irq, softirq, and steal.
    with Path('/proc/stat').open() as counters:
        label, *ticks = counters.readline().split()
    assert label == 'cpu' and len(ticks) >= 8
    ticks = [int(tick) for tick in ticks[:8]]
    return ticks[7], sum(ticks)


def measure(root, carrier, readers, round_index, passes, bodies, stats):
    with ExitStack() as stack:
        fds = []
        for i in range(len(bodies)):
            fd = stack.enter_context((root / f'entry-{i}').open('rb', buffering=0)).fileno()
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            fds.append(fd)
        for _ in range(2):
            for fd, body in zip(fds, bodies, strict=True):
                read(fd, body)
        before = stats()
        order = list(range(len(fds)))
        random.Random(420).shuffle(order)
        start = None

        def start_clock():
            nonlocal start
            start = monotonic_ns()

        gate = Barrier(readers, action=start_clock, timeout=15)

        def stream(indices):
            gate.wait()
            times = [read(fds[i], bodies[i]) for _ in range(passes) for i in indices]
            return times, monotonic_ns()

        stolen, cpu_ticks = cpu_steal()
        with ThreadPoolExecutor(max_workers=readers) as workers:
            jobs = [workers.submit(stream, order[i::readers]) for i in range(readers)]
            streams = [job.result() for job in jobs]
        after_stolen, after_cpu_ticks = cpu_steal()
        total_ns = max(end for _, end in streams) - start
        after = stats()
    times = sorted(t for s, _ in streams for t in s)
    assert len(times) == len(fds) * passes
    delta = {k:after[k] - before[k] for k in after}
    if carrier == 'tidefs':
        assert delta['hits'] == len(times) and delta['hit_bytes'] == len(times)*WIDTH, delta
        assert not any(delta[k] for k in ('misses','fills','refused_fills','evictions','retained_bytes')), delta
        assert 0 < before['retained_bytes'] <= 16 << 20, before
    else:
        assert delta['demand_data_hits'] == len(times), delta
        assert not any(delta[k] for k in ('demand_data_iohits','demand_data_misses',
                                          'prefetch_data_hits','prefetch_data_misses')), delta
    print(json.dumps(dict(carrier=carrier, readers=readers, round=round_index, reads=len(times),
                          elapsed_ns=total_ns, mib_per_second=len(times) * WIDTH * 1e9 / total_ns / (1 << 20),
                          p50_ns=median(times), p95_ns=times[(95 * len(times) - 1) // 100],
                          guest_cpu_ticks=after_cpu_ticks - cpu_ticks, guest_steal_ticks=after_stolen - stolen,
                          stats=delta, cache_before=before)), flush=True)


def run(cli, scratch, rounds, passes):
    scan.require_private_runtime()
    assert not scan.zpool('list', '-H', '-o', 'name'), 'expected no imported ZFS pools'
    scan.configure('one')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='warm-concurrent-', dir=scratch) as root, ExitStack() as cleanup:
        root = Path(root)
        pool = scan.Pool(cli, root / 'tidefs', b'w')
        cleanup.callback(pool.close)
        name = 'qcw' + os.urandom(4).hex()
        member, mount = root / 'zfs.member', root / 'zfs.mount'
        mount.mkdir()
        for path in (pool.member, member):
            with path.open('xb') as f:
                f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        with tide_mount(pool, 'seed') as mounted:
            seed(mounted, bodies)
        scan.zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mount, '-O', 'atime=off',
                   '-O', 'compression=off', '-O', 'checksum=blake3', name, member)
        try:
            seed(mount, bodies)
        finally:
            scan.zpool('export', name)
        for trial in range(rounds):
            shift = trial % len(ARMS)
            for carrier, readers in ARMS[shift:] + ARMS[:shift]:
                if carrier == 'tidefs':
                    with tide_mount(pool, f'trial-{trial}-{readers}') as mounted:
                        measure(mounted, carrier, readers, trial, passes, bodies, lambda: tide_stats(pool))
                else:
                    with zfs_mount(name, member):
                        measure(mount, carrier, readers, trial, passes, bodies, scan.arc_stats)
        def verify(directory):
            for i, body in enumerate(bodies):
                assert (directory / f'entry-{i}').read_bytes() == body, (directory, i)

        with tide_mount(pool, 'verify', '--read-only') as mounted:
            verify(mounted)
        with zfs_mount(name, member, '-o', 'readonly=on'):
            try:
                verify(mount)
            finally:
                # Detach the read-only dataset before exporting its Pool.
                sp.run(['zfs', 'unmount', name], check=True, timeout=30)
    assert not scan.zpool('list', '-H', '-o', 'name')
    print(json.dumps(dict(verified_files=2 * FILES)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=(1, 4, 8), default=4)
    parser.add_argument('--passes', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.passes)
