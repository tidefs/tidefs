#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare concurrent warm reads on disposable TideFS and OpenZFS mounts."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
import ctypes
import json
import os
from pathlib import Path
import random
from statistics import median
import subprocess as sp
import tempfile
from threading import Barrier
from time import clock_gettime_ns, monotonic_ns, thread_time_ns

from warm_timing import scan

FILES = 124
WIDTH = scan.WIDTH
ARMS = (('tidefs', 1), ('openzfs', 1), ('tidefs', 4), ('openzfs', 4))


def seed(root, bodies):
    for i, body in enumerate(bodies):
        assert (root / f'entry-{i}').write_bytes(body) == WIDTH
    sp.run(['sync', '-f', root], check=True, timeout=120)


@contextmanager
def tide_mount(pool, phase, *options, cpu=None):
    # The daemon and its workers inherit the mask at spawn. Keep pool
    # management and status sampling free to run on other vCPUs afterward.
    with cpu_affinity(cpu):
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
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), cache
    keys = ('hits', 'hit_bytes', 'misses', 'fills', 'refused_fills', 'evictions', 'hit_probe_ns')
    return {k:cache['activity'][k] for k in keys} | {'retained_bytes':cache['retained_bytes']}


def read(fd, expected):
    width = len(expected)
    os.posix_fadvise(fd, 0, width, os.POSIX_FADV_DONTNEED)
    start = monotonic_ns()
    body = os.pread(fd, width, 0)
    took = monotonic_ns() - start
    assert body == expected, (fd, len(body), len(expected))
    return took


@contextmanager
def cpu_affinity(cpu):
    if cpu is None:
        yield
        return
    original = os.sched_getaffinity(0)
    os.sched_setaffinity(0, {cpu})
    try:
        yield
    finally:
        os.sched_setaffinity(0, original)


def cpu_steal(cpus=()):
    labels = {'cpu', *(f'cpu{cpu}' for cpu in cpus)}
    result = {}
    with Path('/proc/stat').open() as counters:
        for line in counters:
            label, *ticks = line.split()
            if not label.startswith('cpu'):
                break
            if label in labels:
                # Fields after idle: iowait, irq, softirq, and steal.
                assert len(ticks) >= 8, line
                ticks = [int(tick) for tick in ticks[:8]]
                result[label] = ticks[7], sum(ticks)
    assert result.keys() == labels, result
    return result


def process_cpu_clock(pid):
    # Python exposes clock_gettime_ns but not POSIX clock_getcpuclockid.
    lookup = ctypes.CDLL(None).clock_getcpuclockid
    lookup.argtypes = (ctypes.c_int, ctypes.POINTER(ctypes.c_int))
    lookup.restype = ctypes.c_int
    clock = ctypes.c_int()
    error = lookup(pid, ctypes.byref(clock))
    if error:
        raise OSError(error, os.strerror(error))
    return clock.value


def measure(root, carrier, readers, round_index, passes, bodies, stats, placement=None, sample_cpus=(),
            width=WIDTH, task_cpu=False, owner_pid=None):
    assert width in (4096, WIDTH) and len(bodies[0]) == WIDTH
    assert not task_cpu or readers == 1
    assert not task_cpu or (owner_pid is not None) == (carrier == 'tidefs')
    owner_clock = process_cpu_clock(owner_pid) if owner_pid is not None else None
    targets = bodies if width == WIDTH else [body[:width] for body in bodies]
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
            if task_cpu:
                # Bracket the same workload in both arms. The reader's
                # clock includes page-drop advice and byte comparisons.
                owner_before = clock_gettime_ns(owner_clock) if owner_clock is not None else None
                reader_before = thread_time_ns()
            times = [read(fds[i], targets[i]) for _ in range(passes) for i in indices]
            if not task_cpu:
                return times, monotonic_ns(), None
            reader_cpu = thread_time_ns() - reader_before
            owner_cpu = clock_gettime_ns(owner_clock) - owner_before if owner_clock is not None else None
            return times, monotonic_ns(), dict(reader_cpu_ns=reader_cpu, owner_cpu_ns=owner_cpu)

        with cpu_affinity(placement[0] if placement else None):
            if placement:
                assert os.sched_getaffinity(0) == {placement[0]}
            cpu_before = cpu_steal(sample_cpus)
            with ThreadPoolExecutor(max_workers=readers) as workers:
                jobs = [workers.submit(stream, order[i::readers]) for i in range(readers)]
                streams = [job.result() for job in jobs]
            cpu_after = cpu_steal(sample_cpus)
        cpu_delta = {label: dict(steal_ticks=now[0] - cpu_before[label][0],
                                 cpu_ticks=now[1] - cpu_before[label][1])
                     for label, now in cpu_after.items()}
        steal = cpu_delta.pop('cpu')
        total_ns = max(end for _, end, _ in streams) - start
        after = stats()
    times = sorted(t for s, _, _ in streams for t in s)
    task_clocks = streams[0][2] if task_cpu else {}
    if task_cpu:
        assert 0 < task_clocks['reader_cpu_ns'] <= total_ns, task_clocks
        assert task_clocks['owner_cpu_ns'] is None or task_clocks['owner_cpu_ns'] > 0, task_clocks
    assert len(times) == len(fds) * passes
    delta = {k:after[k] - before[k] for k in after}
    if carrier == 'tidefs':
        assert delta['hits'] == len(times) and delta['hit_bytes'] == len(times)*width, delta
        assert not any(delta[k] for k in ('misses','fills','refused_fills','evictions','retained_bytes')), delta
        assert 0 < before['retained_bytes'] <= 16 << 20, before
    else:
        assert delta['demand_data_hits'] == len(times), delta
        assert not any(delta[k] for k in ('demand_data_iohits','demand_data_misses',
                                          'prefetch_data_hits','prefetch_data_misses')), delta
    print(json.dumps(dict(carrier=carrier, readers=readers, round=round_index, reads=len(times),
                          bytes_per_read=width, elapsed_ns=total_ns,
                          mib_per_second=len(times) * width * 1e9 / total_ns / (1 << 20),
                          p50_ns=median(times), p95_ns=times[(95 * len(times) - 1) // 100],
                          guest_cpu_ticks=steal['cpu_ticks'], guest_steal_ticks=steal['steal_ticks'],
                          cpu_placement=placement, selected_cpu_ticks=cpu_delta,
                          stats=delta, cache_before=before, **task_clocks)), flush=True)


def check_owner_cpu(pid, cpu):
    tasks = Path(f'/proc/{pid}/task')
    assert os.sched_getaffinity(pid) == {cpu}
    for task in tasks.iterdir():
        try:
            assert os.sched_getaffinity(int(task.name)) == {cpu}, task
        except ProcessLookupError:
            # A temporary helper can exit during this check.
            pass


def read_placement(text):
    try:
        reader, owner = map(int, text.split(':'))
    except ValueError:
        raise argparse.ArgumentTypeError('use READER_CPU:OWNER_CPU') from None
    if reader == owner or not {reader, owner} <= os.sched_getaffinity(0):
        raise argparse.ArgumentTypeError('choose two different CPUs from the current affinity mask')
    return reader, owner


def run(cli, scratch, rounds, passes, placement=None, task_cpu=False):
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
        if task_cpu:
            arms = (('tidefs', 1, None), ('openzfs', 1, None))
        elif placement:
            arms = tuple((carrier, 1, cpus) for cpus in (None, placement)
                         for carrier in ('tidefs', 'openzfs'))
        else:
            arms = tuple((carrier, readers, None) for carrier, readers in ARMS)
        for trial in range(rounds):
            shift = trial % len(arms)
            for carrier, readers, cpus in arms[shift:] + arms[:shift]:
                sample_cpus = placement or ()
                widths = (4096, WIDTH) if trial % 2 == 0 else (WIDTH, 4096)
                if not task_cpu:
                    widths = (WIDTH,)
                if carrier == 'tidefs':
                    owner_cpu = cpus[1] if cpus else None
                    with tide_mount(pool, f'trial-{trial}-{readers}-{owner_cpu}', cpu=owner_cpu) as mounted:
                        if cpus:
                            check_owner_cpu(pool.owner.pid, owner_cpu)
                        for width in widths:
                            measure(mounted, carrier, readers, trial, passes, bodies,
                                    lambda: tide_stats(pool), cpus, sample_cpus,
                                    width, task_cpu, pool.owner.pid if task_cpu else None)
                        if cpus:
                            check_owner_cpu(pool.owner.pid, owner_cpu)
                else:
                    with zfs_mount(name, member):
                        # Pin the same reader. ZFS kernel threads are not
                        # TideFS daemon threads and retain their own masks.
                        for width in widths:
                            measure(mount, carrier, readers, trial, passes, bodies, scan.arc_stats,
                                    (cpus[0],) if cpus else None, sample_cpus, width, task_cpu)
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
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--cpu-placement', type=read_placement, metavar='READER:OWNER',
                      help='compare pinned and unpinned one-reader runs on both carriers')
    mode.add_argument('--task-cpu', action='store_true',
                      help='compare reader and TideFS daemon CPU time on 4 KiB and 128 KiB hits')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.passes,
        args.cpu_placement, args.task_cpu)
