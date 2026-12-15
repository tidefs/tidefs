#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an aligned fixed buffered miss while another file hits the owner cache."""

import argparse
import errno
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime

PAGE = 4096
CHUNK = 128 << 10
OFFSET = 43 * PAGE
ATTR_NAME = 'user.tidefs-test'
ATTR_VALUE = b'resident-page metadata control'
DEFERRED_METADATA = 'fixed_reads_deferred_metadata'


def check_metadata_stats(pool, report, expected):
    assert report['activity'][DEFERRED_METADATA] == expected, report
    rows = report['datasets'] + report['uncharged_history'] + report['uncharged_activity']
    activities = [row['mount_activity'] for row in rows if row['mount_activity'] is not None]
    assert sum(row[DEFERRED_METADATA] for row in activities) == expected, activities
    assert sum(row[DEFERRED_METADATA] != 0 for row in activities) == int(expected > 0), activities
    text = pool.status(text=True)
    token = f'{DEFERRED_METADATA}={expected}'
    [activity] = [line for line in text.splitlines() if 'activity since import:' in line]
    assert token in activity.split(), activity
    if expected:
        assert any(token in line.split() for line in text.splitlines()
                   if 'active mounts:' in line or 'uncharged activity ' in line), text


def metadata_during_hold(pool, clients, hot, fd, offset, expected, before, metadata, arm, ready, gate,
                         check_stats):
    def warm():
        start = time.monotonic_ns()
        assert os.pread(hot, PAGE, 0) == pool.payload
        return time.monotonic_ns() - start

    def metadata_read():
        start = time.monotonic_ns()
        assert os.getxattr(hot, ATTR_NAME) == ATTR_VALUE
        return time.monotonic_ns() - start

    primed = metadata in ('primed', 'both')
    deferred = primed or metadata == 'foreign'
    if primed:
        os.posix_fadvise(hot, 0, PAGE, os.POSIX_FADV_DONTNEED)
        warm()
    if metadata in ('foreign', 'same', 'aged', 'no-credit', 'both'):
        assert os.getxattr(fd if metadata == 'same' else hot, ATTR_NAME) == ATTR_VALUE
        if metadata == 'aged':
            time.sleep(.05)
    elif metadata == 'failed':
        try:
            os.getxattr(hot, ATTR_NAME + '-missing')
        except OSError as error:
            assert error.errno == errno.ENODATA, error
        else:
            raise AssertionError('missing attribute was returned')
    arm.touch(exist_ok=False)
    cold = clients.submit(os.pread, fd, PAGE, offset)
    try:
        wait_for_member(pool, cold, ready)
        # Do not discard the warm page in either arm. A hit bypasses even
        # the blocked inline owner and must not refresh its hit signal.
        warm_ns = clients.submit(warm).result(timeout=1)
        attr = clients.submit(metadata_read)
        try:
            attr.result(timeout=1)
            completed = True
        except TimeoutError:
            completed = False
        assert not cold.done()
        if deferred:
            status = pool.status()
            pending = status['mounted_read_cache']
            assert pending['history']['fixed_reads_pending'] == 1, status
            if check_stats:
                check_metadata_stats(pool, pending, int(metadata == 'foreign'))
    finally:
        assert os.write(gate, b'g') == 1
    assert cold.result(timeout=10) == expected
    metadata_ns = attr.result(timeout=10)
    assert completed == deferred, (metadata, metadata_ns)
    after = pool.status()
    report = after['mounted_read_cache']
    activity = report['activity']
    expected_delta = {'hits': int(primed), 'misses': 1, 'fills': 0,
                      'fixed_reads_deferred': int(deferred), 'fixed_reads_inline_busy': 0,
                      'fixed_reads_inline_pool_credit': int(metadata == 'no-credit'),
                      'fixed_reads_inline_unavailable': int(metadata == 'no-credit')}
    assert all(activity[k] - before[k] == v for k, v in expected_delta.items()), (before, activity, expected_delta)
    assert report['history']['fixed_reads_pending'] == report['history']['pending_fills'] == 0, report
    if check_stats:
        check_metadata_stats(pool, report, int(metadata == 'foreign'))
        expected_delta[DEFERRED_METADATA] = int(metadata == 'foreign')
    return dict(signal=metadata, resident_read_ns=warm_ns, metadata_ns=metadata_ns,
                metadata_before_release=completed, activity=expected_delta)


def wait_for_member(pool, read, ready):
    until = time.monotonic() + 8
    while not ready.exists():
        assert pool.owner.poll() is None and not read.done()
        assert time.monotonic() < until, 'member read did not enter the gate'
        time.sleep(.005)


def main(cli, scratch, mode, tail, overflow, metadata, check_stats):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='fixed-buffered-page-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        pool.payload = b'The same Pool serves this warm file.' * 100
        cold = pool.mnt / 'cold'
        parked = [(pool.mnt / f'parked-{i}', random.Random(i).randbytes(CHUNK)) for i in range(2)] if overflow else []
        data = random.Random(42).randbytes(4 * CHUNK + (2048 if tail else 97))
        offset = 4 * CHUNK if tail else OFFSET
        expected_bytes = data[offset:offset + PAGE]
        if tail:
            with_tiny_tail = pool.mnt / 'tiny'
        pool.seed()
        pool.mount('seed-cold')
        if metadata:
            os.setxattr(pool.file, ATTR_NAME, ATTR_VALUE)
        with cold.open('xb', buffering=0) as writer:
            assert writer.write(data) == len(data)
            os.fsync(writer.fileno())
        if metadata:
            os.setxattr(cold, ATTR_NAME, ATTR_VALUE)
        if tail:
            with with_tiny_tail.open('xb', buffering=0) as writer:
                assert writer.write(data[:4 * CHUNK + 2047]) == 4 * CHUNK + 2047
                os.fsync(writer.fileno())
        for path, body in parked:
            with path.open('xb', buffering=0) as writer:
                assert writer.write(body) == len(body)
                os.fsync(writer.fileno())
        pool.export()
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        arm, ready, release = (work / name for name in ('arm', 'ready', 'release'))
        os.mkfifo(release, 0o600)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                        TIDEFS_TEST_STALL_READ='1', TIDEFS_TEST_STALL_READ_MIN=str(2048 if tail else CHUNK),
                        TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                        TIDEFS_TEST_STALL_RELEASE=str(release))
        worker_limit = '1' if mode == 'no-credit' or metadata == 'no-credit' else '3'
        pool.mount('fixed', '--read-only', '--active-worker-limit', worker_limit)
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        with ExitStack() as readers, ThreadPoolExecutor(max_workers=2) as clients:
            hot = readers.enter_context(pool.file.open('rb', buffering=0)).fileno()
            fd = readers.enter_context(cold.open('rb', buffering=0)).fileno()
            for handle in (hot, fd):
                os.posix_fadvise(handle, 0, 0, os.POSIX_FADV_RANDOM)
            assert os.pread(hot, PAGE, 0) == pool.payload
            for path, body in parked:
                pin = readers.enter_context(path.open('rb', buffering=0)).fileno()
                os.posix_fadvise(pin, 0, 0, os.POSIX_FADV_RANDOM)
                assert os.pread(pin, CHUNK, 0) == body
            pre = pool.status()
            before = pre['mounted_read_cache']['activity']
            assert before['fills'] == 1 + len(parked), before
            if overflow:
                assert before['fixed_reads_deferred'] == len(parked), before
                assert pre['mounted_direct_manifest_cache']['pool']['retained_entries'] == len(parked), pre
            gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
            readers.callback(os.close, gate)
            if metadata:
                if check_stats:
                    check_metadata_stats(pool, pre['mounted_read_cache'], 0)
                result = metadata_during_hold(pool, clients, hot, fd, offset, expected_bytes,
                                              before, metadata, arm, ready, gate, check_stats)
                assert os.pread(fd, PAGE, 4 * CHUNK) == data[4 * CHUNK:]
                assert os.pread(fd, PAGE, len(data)) == b''
            else:
                os.posix_fadvise(hot, 0, 0, os.POSIX_FADV_DONTNEED)
                result = owner_hit_during_hold(pool, clients, hot, fd, offset, expected_bytes,
                                               pre, mode, tail, overflow, arm, ready, gate)
                if tail:
                    with with_tiny_tail.open('rb', buffering=0) as tiny:
                        os.posix_fadvise(tiny.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                        os.posix_fadvise(hot, 0, 0, os.POSIX_FADV_DONTNEED)
                        assert os.pread(hot, PAGE, 0) == pool.payload
                        assert os.pread(tiny.fileno(), PAGE, offset) == expected_bytes[:-1]
                else:
                    assert os.pread(fd, PAGE, 4 * CHUNK) == data[4 * CHUNK:]
                assert os.pread(fd, PAGE, len(data)) == b''
                assert pool.activity()['fixed_reads_deferred'] == result.pop('deferred_after_fill')
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('fresh', '--read-only')
        if check_stats:
            pool.activity(**{DEFERRED_METADATA: 0})
        assert cold.read_bytes() == data
        if metadata:
            assert os.getxattr(pool.file, ATTR_NAME) == ATTR_VALUE
        pool.export()
    print(json.dumps(result), flush=True)


def owner_hit_during_hold(pool, clients, hot, fd, offset, expected_bytes, pre,
                          mode, tail, overflow, arm, ready, gate):
    before = pre['mounted_read_cache']['activity']

    def warm():
        start = time.monotonic_ns()
        assert os.pread(hot, PAGE, 0) == pool.payload
        return time.monotonic_ns() - start

    arm.touch(exist_ok=False)
    # Refresh the page-hit signal before starting the slow read.
    warm()
    os.posix_fadvise(hot, 0, 0, os.POSIX_FADV_DONTNEED)
    miss = clients.submit(os.pread, fd, PAGE, offset)
    try:
        wait_for_member(pool, miss, ready)
        if mode == 'page':
            held = pool.status()
            report = held['mounted_read_cache']
            assert report['history']['fixed_reads_pending'] == 1, report
            if overflow:
                charged = lambda status: status['mounted_inode_cache']['retained_bytes']
                assert charged(held) > charged(pre), (pre, held)
                weight = charged(held) - charged(pre)
                assert held['mounted_direct_manifest_cache'] == pre['mounted_direct_manifest_cache'], held
        hit = clients.submit(warm)
        try:
            hit.result(timeout=1.0)
            hit_during_stall = True
        except TimeoutError:
            hit_during_stall = False
        assert not miss.done()
    finally:
        assert os.write(gate, b'g') == 1
    assert miss.result(timeout=10) == expected_bytes
    elapsed = hit.result(timeout=10)
    assert hit_during_stall == (mode == 'page'), (mode, elapsed)
    # The negative controls held the read long enough to expire
    # the signal, so renew it before testing the repeated fill.
    os.posix_fadvise(hot, 0, 0, os.POSIX_FADV_DONTNEED)
    warm()
    for _ in range(2):
        os.posix_fadvise(fd, offset, PAGE, os.POSIX_FADV_DONTNEED)
        assert os.pread(fd, PAGE, offset) == expected_bytes
    after = pool.activity()
    expected = {'hits': 4, 'misses': 2, 'window_fills': 1, 'window_hits': 1,
                'fixed_reads_deferred': 2 if mode == 'page' else 0}
    if mode == 'no-credit':
        expected['fixed_reads_inline_pool_credit'] = 2
    assert all(after[k] - before[k] == v for k, v in expected.items()), (before, after, expected)
    post = pool.status()
    if overflow and mode == 'page':
        assert charged(post) == charged(pre), (pre, post)
        assert post['mounted_direct_manifest_cache'] == pre['mounted_direct_manifest_cache'], post
    history = post['mounted_read_cache']['history']
    assert history['fixed_reads_pending'] == history['pending_fills'] == 0, history
    return dict(mode=mode, tail=tail, overflow=overflow, hit_during_stall=hit_during_stall,
                hit_ns=elapsed, temporary_view_bytes=weight if overflow and mode == 'page' else 0,
                deferred_after_fill=after['fixed_reads_deferred'])


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('mode', choices=('baseline', 'page', 'no-credit'))
    p.add_argument('--tail', action='store_true', help='read exactly 2 KiB at EOF from a 4 KiB request')
    p.add_argument('--overflow', action='store_true', help='occupy both retained views before the held read')
    p.add_argument('--metadata', choices=('resident', 'primed', 'foreign', 'both', 'same', 'aged', 'failed', 'no-credit'),
                   help='test owner metadata while the warm page stays resident')
    p.add_argument('--check-metadata-stats', action='store_true', help='check live handoff attribution in status')
    a = p.parse_args()
    if a.overflow and a.mode == 'no-credit':
        p.error('overflow needs worker credits to prepare the retained views')
    if a.metadata and (a.mode != 'page' or a.tail or a.overflow):
        p.error('--metadata needs page mode without --tail or --overflow')
    if a.check_metadata_stats and not a.metadata:
        p.error('--check-metadata-stats requires --metadata')
    main(a.cli.resolve(strict=True), a.scratch.resolve(strict=True), a.mode, a.tail, a.overflow,
         a.metadata, a.check_metadata_stats)
