#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check warm owner-cache hits while a sibling FUSE receiver waits on a member."""

import argparse
from concurrent.futures import ThreadPoolExecutor, wait
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from subprocess import DEVNULL, PIPE, Popen, TimeoutExpired, run
import sys
import tempfile
from threading import Event
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, mounted, require_private_runtime


def status_command(pool):
    return [pool.cli, 'pool', 'status', pool.name, '--cache-only', '--json']


def parse_sample(pool, code, stdout, stderr):
    payload = json.loads(stdout)
    if code != 0:
        assert payload.get('kind') == 'owner_busy' and payload.get('retryable') is True, (
            pool.owner.poll(), payload, stderr)
        return 'owner_busy', None
    assert payload['mounted_cache_host_admission'] == 'reserved', payload
    cache = payload['mounted_read_cache']
    assert cache['import_id'], cache
    return 'sample', cache


def sample(pool):
    try:
        reply = run(status_command(pool), stdin=DEVNULL, capture_output=True,
                    text=True, timeout=3, env=pool.env)
    except TimeoutExpired:
        return 'timeout', None
    return parse_sample(pool, reply.returncode, reply.stdout, reply.stderr)


def stop(process):
    if process.poll() is None:
        process.kill()
    process.wait(timeout=5)


def gated_sample(pool, process):
    try:
        stdout, stderr = process.communicate('go\n', timeout=3)
    except TimeoutExpired:
        stop(process)
        return 'timeout', None
    return parse_sample(pool, process.returncode, stdout, stderr)


def complete_sample(pool):
    for _ in range(10):
        state, cache = sample(pool)
        if state == 'sample' and cache['activity'] is not None:
            coverage = cache['sampling']
            assert coverage['sampled_mounts'] == 2 and not coverage['unavailable_mounts'], cache
            assert coverage['retired_activity_complete'], cache
            return cache
        time.sleep(.025)
    raise AssertionError((state, cache))


def file_hit_delta(before, after):
    assert before['import_id'] == after['import_id']
    rows = {r['dataset_id']: r['mount_activity'] for r in before['datasets']}
    assert len(rows) == 2, rows
    deltas = {r['dataset_id']: r['mount_activity']['hits'] - rows[r['dataset_id']]['hits']
              for r in after['datasets']}
    assert deltas == dict.fromkeys(rows, 1), deltas
    assert after['activity']['hits'] - before['activity']['hits'] == 2
    assert after['activity']['hit_bytes'] - before['activity']['hit_bytes'] == 8192
    return deltas


def advise(fd):
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)


def exact(fd, expected):
    assert os.pread(fd, len(expected), 0) == expected
    return time.monotonic_ns()


def measure(pool, child, bodies, cold, arm, ready, release):
    with ExitStack() as stack:
        # Keep the FUSE reader descriptors out of the launcher. Only the
        # shell starts here; the real named command runs during the hold.
        launcher = stack.enter_context(Popen(
            ['sh', '-ec', 'IFS= read -r go; test "$go" = go; exec "$@"', 'status',
             *status_command(pool)], stdin=PIPE, stdout=PIPE, stderr=PIPE,
            text=True, env=pool.env))
        stack.callback(stop, launcher)
        paths = (pool.mnt, child)
        hot_fds = [stack.enter_context((path / 'hot').open('rb', buffering=0)).fileno() for path in paths]
        cold_fd = stack.enter_context((paths[cold] / 'cold').open('rb', buffering=0)).fileno()
        for fd in [*hot_fds, cold_fd]:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for fd, body in zip(hot_fds, bodies):
            exact(fd, body)
            advise(fd)
        before_control = complete_sample(pool)
        for fd, body in zip(hot_fds, bodies):
            exact(fd, body)
            advise(fd)
        before = complete_sample(pool)
        file_hit_delta(before_control, before)
        assert before['retained_bytes'] == before_control['retained_bytes']

        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK | os.O_CLOEXEC)
        stack.callback(os.close, gate)
        tasks = stack.enter_context(ThreadPoolExecutor(max_workers=4))
        arm.touch(exist_ok=False)
        launched = time.monotonic()
        held = tasks.submit(exact, cold_fd, bodies[2 + cold])
        try:
            deadline = launched + 5
            while not ready.exists() and not held.done() and time.monotonic() < deadline:
                time.sleep(.01)
            assert ready.exists() and not held.done(), 'cold read did not park at its member'
            parked = time.monotonic()
            assert parked < deadline, 'late member gate witness'
            started = [Event(), Event()]

            def warm(i):
                started[i].set()
                return exact(hot_fds[i], bodies[i])

            hot = [tasks.submit(warm, i) for i in range(2)]
            assert all(event.wait(timeout=1) for event in started)
            status = tasks.submit(gated_sample, pool, launcher)
            wait(hot, timeout=max(0, parked + 1 - time.monotonic()))
            completed, _ = wait([status], timeout=max(0, parked + 2 - time.monotonic()))
            assert not held.done(), 'cold reply escaped before release'
        except Exception:
            print(f'held arm failed {time.monotonic() - launched:.2f} s after launch', file=sys.stderr)
            raise
        finally:
            released = time.monotonic_ns()
            assert os.write(gate, b'g') == 1
        assert held.result(timeout=10) >= released
        assert released < int((parked + 5) * 1_000_000_000), 'late release invalidates the hold'
        state, cache = status.result(timeout=10)
        if cache is not None:
            assert cache['import_id'] == before['import_id'], cache
        during = cache if completed else None
        finish = [future.result(timeout=10) for future in hot]
        after = complete_sample(pool)
        delta = file_hit_delta(before, after)
        assert after['activity']['misses'] > before['activity']['misses']
        assert after['activity']['fixed_reads_deferred'] == before['activity']['fixed_reads_deferred'] == 0
        assert after['activity']['evictions'] == before['activity']['evictions']
        assert after['activity']['sibling_grants'] == before['activity']['sibling_grants']
        assert finish[cold] >= released, 'same receiver progressed during an inline hold'
        return dict(cold_mount=('root', 'child')[cold], same_mount_before_release=False,
                    sibling_before_release=finish[1 - cold] < released,
                    status_before_release=state if completed else 'pending',
                    status_result=state,
                    coverage=None if during is None else during['sampling'],
                    complete_activity=during is not None and during['activity'] is not None,
                    same_import=during is not None, hold_ns=released - int(parked * 1_000_000_000),
                    hits_by_dataset=delta,
                    charged_before=before['retained_bytes'], charged_after=after['retained_bytes'])


def main(cli, scratch, pairs, reverse):
    require_private_runtime()
    configure('one')
    bodies = tuple(random.Random(800 + i).randbytes(4096 if i < 2 else 512 << 10) for i in range(4))
    with tempfile.TemporaryDirectory(prefix='sibling-cache-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        child = work / 'child'
        child.mkdir()
        dataset = pool.name + '/child'

        def detach():
            if mounted(child):
                run(['umount', '--lazy', '--no-canonicalize', child], check=True, timeout=10)

        stack.callback(pool.close)
        stack.callback(detach)

        def mount_child(ro=False):
            pool.ctl('filesystem', 'mount', dataset, child, *(['--read-only'] if ro else []))
            assert mounted(child) and child.stat().st_dev != pool.mnt.stat().st_dev
            for path in (pool.mnt, child):
                flags = os.statvfs(path).f_flag
                assert bool(flags & os.ST_RDONLY) == ro and flags & os.ST_NOATIME, path

        def export():
            pool.ctl('filesystem', 'unmount', dataset)
            assert not mounted(child)
            pool.export()

        pool.seed()
        pool.mount('seed-datasets', '--options', 'noatime')
        pool.ctl('dataset', 'create', 'filesystem', dataset, '--no-mount')
        mount_child()
        for i, path in enumerate((pool.mnt, child)):
            for name, body in (('hot', bodies[i]), ('cold', bodies[2 + i])):
                with (path / name).open('xb', buffering=0) as writer:
                    assert writer.write(body) == len(body)
                    os.fsync(writer.fileno())
        export()

        probe = work / 'stall.so'
        run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
             '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        for trial in range(2 * pairs):
            arm, ready, release = [work / f'{name}-{trial}' for name in ('arm', 'ready', 'release')]
            os.mkfifo(release, 0o600)
            pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                            TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                            TIDEFS_TEST_STALL_RELEASE=str(release), TIDEFS_TEST_STALL_READ='1',
                            TIDEFS_TEST_STALL_READ_MIN=str(64 << 10))
            pool.mount(f'hold-{trial}', '--options', 'noatime')
            # Only the mounted owner needs the interposer.
            del pool.env['LD_PRELOAD']
            try:
                mount_child()
                row = measure(pool, child, bodies, (trial + reverse) % 2, arm, ready, release)
            except Exception:
                print(f'held arm {trial}: owner exit {pool.owner.poll()}', file=sys.stderr)
                print((pool.row / f'hold-{trial}.log').read_text(), file=sys.stderr)
                raise
            export()
            print(json.dumps(row), flush=True)

        pool.mount('verify', '--read-only', '--options', 'noatime')
        mount_child(ro=True)
        for i, path in enumerate((pool.mnt, child)):
            assert (path / 'hot').read_bytes() == bodies[i]
            assert (path / 'cold').read_bytes() == bodies[2 + i]
        export()
        print(json.dumps(dict(verified_files=4, pairs=pairs)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--pairs', type=int, choices=range(1, 7), default=1)
    parser.add_argument('--reverse', action='store_true', help='hold the child mount first')
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.pairs, args.reverse)
