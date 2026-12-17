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


def main(cli, scratch, mode, check_activity, direct_only, writable, buffered, whole):
    if os.geteuid() or os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt'):
        raise ValueError('run as root in a disposable private mount namespace')
    assert not direct_only or (check_activity and mode == 'progress' and writable is None)
    assert not buffered or (not direct_only and not check_activity)
    assert not whole or buffered
    assert not (buffered and writable) or whole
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
        payload_bytes = 128 * 1024 if whole else 1024 * 1024 - (733 if buffered else 0)
        payload = random.Random(420).randbytes(payload_bytes)
        cold_path = pool.mnt / ('buffered-source' if buffered else 'direct-source')
        with cold_path.open('xb', buffering=0) as writer:
            assert writer.write(payload) == len(payload)
            os.fsync(writer.fileno())
        sibling = pool.mnt / 'sibling'
        if writable:
            with sibling.open('xb', buffering=0) as writer:
                assert writer.write(b'seed') == 4
                os.fsync(writer.fileno())
        target = f'{pool.name}@before-read'
        admitted_file = payload
        if writable == 'rollback':
            pool.ctl('snapshot', 'create', target)
            with cold_path.open('r+b', buffering=0) as writer:
                offset = 17 if buffered else 128 * 1024 + 17
                assert os.pwrite(writer.fileno(), b'live bytes', offset) == 10
                os.fsync(writer.fileno())
            admitted_file = payload[:offset] + b'live bytes' + payload[offset + 10:]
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
        access = () if writable else ('--read-only',)
        pool.mount('view', *access, '--options', 'noatime', '--active-worker-limit', limit)
        assert bool(os.statvfs(pool.mnt).f_flag & os.ST_RDONLY) == (writable is None)
        assert os.statvfs(pool.mnt).f_flag & os.ST_NOATIME
        with ExitStack() as readers:
            if not direct_only:
                hot_fd = readers.enter_context(pool.file.open('rb', buffering=0)).fileno()
                assert os.pread(hot_fd, 8192, 0) == pool.payload
                before = pool.activity(fills=1)
                pool.payload_residency(files=1, file_bytes=len(pool.payload))
                os.posix_fadvise(hot_fd, 0, 0, os.POSIX_FADV_DONTNEED)

            offset, size = (0, len(payload)) if buffered else (128 * 1024, 256 * 1024)
            expected_file = admitted_file
            if writable:
                sibling_fd = readers.enter_context(sibling.open('r+b', buffering=0)).fileno()
                if writable in ('overwrite', 'truncate'):
                    edit_fd = readers.enter_context(cold_path.open('r+b', buffering=0)).fileno()

            def cold_read():
                if buffered:
                    return os.pread(cold_fd, size, offset)
                with mmap.mmap(-1, size) as buf:
                    count = os.preadv(cold_fd, [buf], offset)
                    return buf[:count]

            def sync_sibling():
                assert os.pwrite(sibling_fd, b'sync', 0) == 4
                os.fsync(sibling_fd)

            def edit_file():
                if writable == 'overwrite':
                    assert os.pwrite(edit_fd, b'new bytes', offset + 17) == 9
                elif writable == 'truncate':
                    os.ftruncate(edit_fd, offset + 4196)
                else:
                    pool.ctl('snapshot', 'rollback', target)

            def warm():
                start = time.monotonic_ns()
                assert os.pread(hot_fd, 8192, 0) == pool.payload
                return time.monotonic_ns() - start

            with ThreadPoolExecutor(max_workers=2) as clients:
                # Install the clean direct view after the unrelated setup
                # and status checks, just before the held request.
                cold_fd = os.open(cold_path, os.O_RDONLY if buffered else os.O_RDONLY | os.O_DIRECT)
                readers.callback(os.close, cold_fd)
                if buffered:
                    policy = os.POSIX_FADV_RANDOM if writable else os.POSIX_FADV_SEQUENTIAL
                    os.posix_fadvise(cold_fd, 0, 0, policy)
                gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
                readers.callback(os.close, gate)
                arm.touch(exist_ok=False)
                cold_call = clients.submit(cold_read)
                try:
                    wait_for(ready, pool.owner)
                    assert not cold_call.done(), 'cold read replied before the member was released'
                    if check_activity and mode == 'progress':
                        report = check_worker_activity(pool, pending=1, deferred=1, busy=0, unavailable=0)
                        assert bool(report['uncharged_history']) == direct_only, report
                    if buffered and mode == 'progress':
                        report = pool.status()['mounted_read_cache']
                        assert report['history']['fixed_reads_pending'] == 1, report
                        assert report['history']['pending_fills'] == 1, report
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
                        assert clients.submit(cold_read).result(timeout=3) == admitted_file[offset:offset + size]
                        check_worker_activity(pool, pending=1, deferred=1, busy=1, unavailable=0)
                    if writable and mode == 'progress':
                        clients.submit(sync_sibling).result(timeout=3)
                        if buffered and writable == 'rollback':
                            refusal = sp.run([pool.cli, 'snapshot', 'rollback', target], env=pool.env,
                                             capture_output=True, text=True, timeout=3)
                            assert refusal.returncode and 'mounted buffered read pending' in refusal.stderr, refusal
                        elif writable != 'unchanged':
                            clients.submit(edit_file).result(timeout=3)
                        if writable == 'overwrite':
                            start = offset + 17
                            expected_file = payload[:start] + b'new bytes' + payload[start + 9:]
                        elif writable == 'truncate':
                            expected_file = payload[:offset + 4196]
                        elif writable == 'rollback' and not buffered:
                            expected_file = payload
                    assert not cold_call.done(), 'cold read replied early'
                finally:
                    assert os.write(gate, b'g') == 1
                assert cold_call.result(timeout=10) == expected_file[offset:offset + size]
                if buffered:
                    assert os.pread(cold_fd, size, offset) == expected_file
                    assert os.pread(cold_fd, 4096, len(expected_file)) == b''
                if mode == 'progress' and writable in ('overwrite', 'truncate'):
                    os.fsync(edit_fd)
                if not direct_only:
                    elapsed = warm_call.result(timeout=10)
            if check_activity:
                deferred = int(mode == 'progress')
                report = check_worker_activity(pool, pending=0, deferred=deferred, busy=deferred,
                                               unavailable=1 - deferred)
                assert bool(report['uncharged_history']) == (direct_only or writable == 'rollback'), report
            if not direct_only:
                assert overlap == (mode == 'progress'), (mode, overlap, elapsed)
                after = pool.activity()
                expected = dict(hits=1, hit_bytes=len(pool.payload))
                if not (buffered and writable):
                    expected['fills'] = int(whole)
                if buffered:
                    assert after['misses'] > before['misses']
                    assert (after['fixed_reads_deferred'] > 0) == (mode == 'progress'), after
                    assert pool.status()['mounted_read_cache']['history']['pending_fills'] == 0
                else:
                    expected['misses'] = 0
                for k, expected in expected.items():
                    assert after[k] - before[k] == expected, (k, before, after)
                if whole and not writable:
                    pool.payload_residency(files=2, file_bytes=len(pool.payload) + len(payload))
                    os.posix_fadvise(cold_fd, 0, 0, os.POSIX_FADV_DONTNEED)
                    assert cold_read() == payload
                    pool.activity(hits=after['hits'] + 1, fills=after['fills'])
                assert os.pread(hot_fd, 8192, 0) == pool.payload
            if buffered and writable == 'rollback' and mode == 'progress':
                pool.ctl('snapshot', 'rollback', target)
                expected_file = payload
                assert cold_path.read_bytes() == expected_file
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reopen', '--read-only')
        assert pool.file.read_bytes() == pool.payload and cold_path.read_bytes() == expected_file
        if writable:
            assert sibling.read_bytes() == (b'sync' if mode == 'progress' and writable != 'rollback' else b'seed')
        pool.export()
        print(json.dumps(dict(mode=mode, hit_during_stall=overlap, hit_ns=elapsed,
                              verified_activity=check_activity, direct_only=direct_only,
                              writable=writable, buffered=buffered)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('progress', 'serial', 'without-credit'))
    parser.add_argument('--check-activity', action='store_true')
    parser.add_argument('--direct-only', action='store_true')
    parser.add_argument('--buffered', action='store_true', help='hold a buffered miss; writable cases require --whole')
    parser.add_argument('--whole', action='store_true', help='check a 128 KiB whole-file fill')
    parser.add_argument('--writable', choices=('unchanged', 'overwrite', 'truncate', 'rollback'))
    args = parser.parse_args()
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode,
         args.check_activity, args.direct_only, args.writable, args.buffered, args.whole)
