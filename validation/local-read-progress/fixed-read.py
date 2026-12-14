#!/usr/bin/env python3
"""Hold a member read and check a buffered owner hit on the same FUSE mount."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import json
import mmap
import os
from pathlib import Path
import random
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure


def wait_for(path, owner):
    until = time.monotonic() + 8
    while not path.exists():
        assert owner.poll() is None, owner.returncode
        assert time.monotonic() < until, f'member read did not reach {path}'
        time.sleep(.005)


def check_worker_activity(pool, *, pending, deferred, busy, unavailable):
    report = pool.status()['mounted_read_cache']
    [row] = report['datasets'] + report['uncharged_history']
    expected = dict(fixed_reads_deferred=deferred, fixed_reads_inline_busy=busy,
                    fixed_reads_inline_unavailable=unavailable)
    for activity in (report['activity'], row['mount_activity']):
        assert all(activity[k] == v for k, v in expected.items()), (activity, expected)
    assert report['history']['fixed_reads_pending'] == row['mount_history']['fixed_reads_pending'] == pending
    lines = [line.strip() for line in pool.status(text=True).splitlines()]
    [total] = [line for line in lines if line.startswith('read history:')]
    assert f'fixed_reads_pending={pending}' in total.split(), total
    needle = 'uncharged activity ' if report['uncharged_history'] else 'active mounts:'
    rows = [line for line in lines if needle in line]
    assert any(all(f'{k}={v}' in row.split() for k, v in expected.items()) for row in rows), (rows, expected)
    return report


def main(cli, scratch, mode, check_activity, direct_only):
    if os.geteuid() or os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt'):
        raise ValueError('run as root in a disposable private mount namespace')
    assert not direct_only or (check_activity and mode == 'progress')
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    work = Path(tempfile.mkdtemp(prefix='fixed-read-worker-', dir=scratch))
    with ExitStack() as stack:
        pool = Pool(cli, work / 'pool', b'p')
        stack.callback(pool.close)
        pool.payload = b'buffered owner hit' * 223
        pool.seed()
        pool.mount('seed-cold')
        payload = random.Random(420).randbytes(1024 * 1024)
        cold_path = pool.mnt / 'direct-source'
        with cold_path.open('xb', buffering=0) as writer:
            assert writer.write(payload) == len(payload)
            os.fsync(writer.fileno())
        pool.export()

        arm, ready, release = (work / key for key in ('arm', 'ready', 'release'))
        os.mkfifo(release, 0o600)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_READ='1',
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member), TIDEFS_TEST_STALL_ARM=str(arm),
                        TIDEFS_TEST_STALL_READY=str(ready), TIDEFS_TEST_STALL_RELEASE=str(release))
        if mode == 'progress':
            pool.env['TIDEFS_TEST_STALL_WORKER'] = 'tidefs-read-'
        limit = '0' if mode == 'without-credit' else '3'
        pool.mount('fixed', '--read-only', '--options', 'noatime', '--active-worker-limit', limit)
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        assert os.statvfs(pool.mnt).f_flag & os.ST_NOATIME
        cold_fd = os.open(cold_path, os.O_RDONLY | os.O_DIRECT)
        with ExitStack() as readers:
            readers.callback(os.close, cold_fd)
            if not direct_only:
                hot_fd = readers.enter_context(pool.file.open('rb', buffering=0)).fileno()
                assert os.pread(hot_fd, 8192, 0) == pool.payload
                before = pool.activity(fills=1)
                pool.payload_residency(files=1, file_bytes=len(pool.payload))
                os.posix_fadvise(hot_fd, 0, 0, os.POSIX_FADV_DONTNEED)

            def direct():
                offset, size = 128 * 1024, 256 * 1024
                with mmap.mmap(-1, size) as buf:
                    assert os.preadv(cold_fd, [buf], offset) == size
                    assert buf[:] == payload[offset:offset + size]

            def warm():
                start = time.monotonic_ns()
                assert os.pread(hot_fd, 8192, 0) == pool.payload
                return time.monotonic_ns() - start

            with ThreadPoolExecutor(max_workers=2) as clients:
                arm.touch(exist_ok=False)
                direct_call = clients.submit(direct)
                try:
                    wait_for(ready, pool.owner)
                    assert not direct_call.done(), 'direct read replied before the member was released'
                    if check_activity and mode == 'progress':
                        report = check_worker_activity(pool, pending=1, deferred=1, busy=0, unavailable=0)
                        assert bool(report['uncharged_history']) == direct_only, report
                    if not direct_only:
                        warm_call = clients.submit(warm)
                        try:
                            warm_call.result(timeout=1.0)
                            overlap = True
                        except TimeoutError:
                            overlap = False
                    else:
                        overlap = elapsed = None
                    if check_activity and mode == 'progress':
                        # One admitted job is still held. The same valid direct
                        # handle can take inline fallback without taking its slot.
                        clients.submit(direct).result(timeout=3)
                        check_worker_activity(pool, pending=1, deferred=1, busy=1, unavailable=0)
                    assert not direct_call.done(), 'direct read replied early'
                finally:
                    if ready.exists():
                        gate = os.open(release, os.O_WRONLY | os.O_NONBLOCK)
                        try:
                            assert os.write(gate, b'g') == 1
                        finally:
                            os.close(gate)
                direct_call.result(timeout=10)
                if not direct_only:
                    elapsed = warm_call.result(timeout=10)
            if check_activity:
                deferred = int(mode == 'progress')
                report = check_worker_activity(pool, pending=0, deferred=deferred, busy=deferred,
                                               unavailable=1 - deferred)
                assert bool(report['uncharged_history']) == direct_only, report
            if not direct_only:
                assert overlap == (mode == 'progress'), (mode, overlap, elapsed)
                after = pool.activity()
                for k, expected in dict(hits=1, hit_bytes=len(pool.payload), misses=0, fills=0).items():
                    assert after[k] - before[k] == expected, (k, before, after)
                assert os.pread(hot_fd, 8192, 0) == pool.payload
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reopen', '--read-only')
        assert pool.file.read_bytes() == pool.payload and cold_path.read_bytes() == payload
        pool.export()
        print(json.dumps(dict(mode=mode, hit_during_stall=overlap, hit_ns=elapsed,
                              verified_activity=check_activity, direct_only=direct_only)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('progress', 'serial', 'without-credit'))
    parser.add_argument('--check-activity', action='store_true')
    parser.add_argument('--direct-only', action='store_true')
    args = parser.parse_args()
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode,
         args.check_activity, args.direct_only)
