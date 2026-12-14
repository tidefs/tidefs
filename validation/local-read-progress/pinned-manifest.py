#!/usr/bin/env python3
"""Count member reads on the fixed direct-read worker path."""

import argparse
from contextlib import ExitStack
import json
import mmap
import os
from pathlib import Path
import random
import subprocess as sp
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime


def worker_reads(owner):
    threads = Path('/proc', str(owner.pid), 'task')
    workers = [task for task in threads.iterdir()
               if (task / 'comm').read_text().startswith('tidefs-read-')]
    assert len(workers) == 2, workers
    return sum(int(line.split()[1]) for task in workers
               for line in (task / 'io').read_text().splitlines() if line.startswith('syscr:'))


def main(cli, scratch, reference, short_frame):
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    span = 256 << 10
    data = random.Random(424).randbytes(64 * span)
    with tempfile.TemporaryDirectory(prefix='pinned-manifest-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(cli, Path(work) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('seed-large')
        path = pool.mnt / 'large'
        with path.open('xb', buffering=0) as writer:
            for i in range(0, len(data), 4 * span):
                assert writer.write(data[i:i + 4 * span]) == 4 * span
            os.fsync(writer.fileno())
        pool.export()
        if short_frame:
            probe = Path(work) / 'stall.so'
            arm, marker = (Path(work) / name for name in ('arm', 'short-frame'))
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                    '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
            pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_ARM=str(arm),
                            TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                            TIDEFS_TEST_SHORT_PAIRED_FRAME=str(marker))
        pool.mount('read-only', '--read-only', '--options', 'noatime', '--active-worker-limit', '3')
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        with ExitStack() as readers:
            buf = readers.enter_context(mmap.mmap(-1, span))
            direct = os.open(path, os.O_RDONLY | os.O_DIRECT)
            readers.callback(os.close, direct)

            def read(i):
                offset = (17 * i % 64) * span
                assert os.preadv(direct, [buf], offset) == span
                assert buf[:] == data[offset:offset + span]

            read(0)
            if short_frame:
                arm.touch(exist_ok=False)
                read(1)
                assert marker.exists(), 'did not shorten a whole payload frame'
            before = pool.activity()
            start = worker_reads(pool.owner)
            for i in range(1, 65):
                read(i)
            requests = worker_reads(pool.owner) - start
            after = pool.activity()
            deferred = after['fixed_reads_deferred'] - before['fixed_reads_deferred']
            busy = after['fixed_reads_inline_busy'] - before['fixed_reads_inline_busy']
            # A new request can arrive just after the previous FUSE reply,
            # before the worker finishes signaling the session slot. Do not
            # count that inline request as a zero-syscall worker read.
            assert deferred >= 48 and deferred + busy == 64, (deferred, busy)
            assert all(after[k] == before[k] for k in (
                'fixed_reads_inline_unavailable', 'fills', 'window_fills',
            )), (before, after)
            rate = requests / deferred
            if reference is not None:
                assert rate < reference, (rate, reference, requests, deferred)
            print(json.dumps(dict(direct_requests=64, worker_read_syscalls=requests,
                                  deferred=deferred, busy=busy, syscalls_per_worker_read=rate,
                                  short_frame=short_frame)), flush=True)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', type=float)
    parser.add_argument('--short-frame', action='store_true')
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reference, args.short_frame)
