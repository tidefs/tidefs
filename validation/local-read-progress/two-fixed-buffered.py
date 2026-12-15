#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold two independent buffered misses and read a warm file on that mount."""

import argparse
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

SIZE = 128 << 10


def wait_for(path, owner):
    until = time.monotonic() + 8
    while not path.exists():
        assert owner.poll() is None, owner.returncode
        assert time.monotonic() < until, f'member read did not reach {path}'
        time.sleep(.005)


def main(cli, scratch, mode):
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    host_limit = 2 if mode == 'host-credit' else 3
    (workers / 'limit').write_text(f'{host_limit}\n')
    for i in range(host_limit):
        (workers / f'slot-{i}').touch(exist_ok=False)
    overlapping = mode == 'two'
    refusal = {'baseline': 'busy', 'pool-credit': 'pool_credit', 'host-credit': 'host_credit'}.get(mode)
    with tempfile.TemporaryDirectory(prefix='two-fixed-buffered-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        pool.payload = b'The same Pool serves this warm file.' * 100
        cold = [(pool.mnt / f'cold-{i}', random.Random(i).randbytes(SIZE)) for i in range(2)]
        pool.seed()
        pool.mount('seed-cold')
        for path, data in cold:
            with path.open('xb', buffering=0) as writer:
                assert writer.write(data) == SIZE
                os.fsync(writer.fileno())
        pool.export()
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        gates = [(work / f'arm-{i}', work / f'ready-{i}', work / f'release-{i}') for i in range(2)]
        for prefix, (arm, ready, release) in zip(('STALL', 'DISJOINT'), gates):
            os.mkfifo(release, 0o600)
            pool.env.update({f'TIDEFS_TEST_{prefix}_ARM': str(arm),
                             f'TIDEFS_TEST_{prefix}_READY': str(ready),
                             f'TIDEFS_TEST_{prefix}_RELEASE': str(release)})
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                        TIDEFS_TEST_STALL_READ='1', TIDEFS_TEST_STALL_SECOND_READ='1')
        pool.mount('read-only', '--read-only', '--active-worker-limit', '2' if mode == 'pool-credit' else '3')
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        with ExitStack() as readers, ThreadPoolExecutor(max_workers=3) as clients:
            hot = readers.enter_context(pool.file.open('rb', buffering=0))
            assert os.pread(hot.fileno(), SIZE, 0) == pool.payload
            before = pool.activity(fills=1)
            os.posix_fadvise(hot.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
            handles = [readers.enter_context(path.open('rb', buffering=0)).fileno() for path, _ in cold]
            for fd in handles:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            fifo = [os.open(release, os.O_RDWR | os.O_NONBLOCK) for _, _, release in gates]
            for fd in fifo:
                readers.callback(os.close, fd)

            def warm():
                start = time.monotonic_ns()
                assert os.pread(hot.fileno(), SIZE, 0) == pool.payload
                return time.monotonic_ns() - start

            second_released = False
            try:
                gates[0][0].touch(exist_ok=False)
                first = clients.submit(os.pread, handles[0], SIZE, 0)
                wait_for(gates[0][1], pool.owner)
                gates[1][0].touch(exist_ok=False)
                second = clients.submit(os.pread, handles[1], SIZE, 0)
                wait_for(gates[1][1], pool.owner)
                assert not first.done() and not second.done()
                if overlapping:
                    report = pool.status()['mounted_read_cache']
                    assert report['history']['fixed_reads_pending'] == report['history']['pending_fills'] == 2, report
                hot_read = clients.submit(warm)
                try:
                    hot_read.result(timeout=1.0)
                    hit_during_stall = True
                except TimeoutError:
                    hit_during_stall = False
                assert not first.done() and not second.done()
                if overlapping:
                    assert os.write(fifo[1], b'g') == 1
                    second_released = True
                    assert second.result(timeout=3) == cold[1][1]
                    assert not first.done()
                    history = pool.status()['mounted_read_cache']['history']
                    assert history['fixed_reads_pending'] == history['pending_fills'] == 1, history
            finally:
                if not second_released:
                    assert os.write(fifo[1], b'g') == 1
                assert os.write(fifo[0], b'g') == 1
            for i, job in enumerate((first, second)):
                assert job.result(timeout=10) == cold[i][1]
                assert os.pread(handles[i], 1, SIZE) == b''
            elapsed = hot_read.result(timeout=10)
            assert hit_during_stall == overlapping, (mode, elapsed)
            after = pool.activity()
            expected = {'hits': 1, 'misses': 2, 'fills': 2,
                        'fixed_reads_deferred': 2 if overlapping else 1}
            if refusal:
                expected['fixed_reads_inline_' + refusal] = 1
            assert all(after[k] - before[k] == v for k, v in expected.items()), (before, after, expected)
            history = pool.status()['mounted_read_cache']['history']
            assert history['fixed_reads_pending'] == history['pending_fills'] == 0, history
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('fresh', '--read-only')
        assert all(path.read_bytes() == data for path, data in cold)
        pool.export()
    print(json.dumps(dict(mode=mode, hit_during_stall=hit_during_stall, hit_ns=elapsed)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('mode', choices=('baseline', 'two', 'pool-credit', 'host-credit'))
    a = p.parse_args()
    main(a.cli.resolve(strict=True), a.scratch.resolve(strict=True), a.mode)
