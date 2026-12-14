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
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime


def worker_reads(owner):
    threads = Path('/proc', str(owner.pid), 'task')
    workers = [task for task in threads.iterdir()
               if (task / 'comm').read_text().startswith('tidefs-read-')]
    assert len(workers) == 2, workers
    return sum(int(line.split()[1]) for task in workers
               for line in (task / 'io').read_text().splitlines() if line.startswith('syscr:'))


def manifest_stats(pool, *, check_text=False):
    report = pool.status()['mounted_direct_manifest_cache']
    stats = report['pool']
    dataset, = report['datasets']
    assert dataset == dict(dataset_id='00000000-0000-0000-0000-000000000000', stats=stats), report
    if check_text:
        lines = [line.strip() for line in pool.status(text=True).splitlines()]
        for prefix in ('pinned manifest cache (Pool): ', f"pinned manifest dataset {dataset['dataset_id']}: "):
            line, = [line for line in lines if line.startswith(prefix)]
            assert dict(pair.split('=') for pair in line[len(prefix):].split()) == {
                key: str(value) for key, value in stats.items()
            }, (line, stats)
    return stats


def main(cli, scratch, reference, reference_rate, check_status, short_frame):
    require_private_runtime()
    configure('two' if check_status else 'one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    limit = 6 if check_status else 3
    (workers / 'limit').write_text(f'{limit}\n')
    for i in range(limit):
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
                            TIDEFS_TEST_SHORT_VECTORED_FRAME=str(marker))
        pool.mount('read-only', '--read-only', '--options', 'noatime', '--active-worker-limit', '3')
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        if check_status:
            other = Pool(cli, Path(work) / 'other', b'z')
            stack.callback(other.close)
            other.seed()
            other.mount('idle', '--read-only')
            empty = dict(hits=0, misses=0, fills=0, retained_entries=0, retained_bytes=0)
            assert manifest_stats(other) == manifest_stats(pool, check_text=True) == empty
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
                for i in range(1, 5):
                    read(i)
                    if marker.exists():
                        break
                assert marker.exists(), 'did not shorten a whole vectored payload frame'
            if check_status:
                before = manifest_stats(pool)
                assert before == dict(empty, misses=1, fills=1, retained_entries=1,
                                      retained_bytes=before['retained_bytes']), before
                assert 0 < before['retained_bytes'] <= 16 * 1024, before
                read(1)
                resident = manifest_stats(pool, check_text=True)
                assert resident == dict(before, hits=1), resident
                assert manifest_stats(other) == empty
            else:
                before = pool.activity()
                start = worker_reads(pool.owner)
                for i in range(1, 65):
                    read(i)
                requests = worker_reads(pool.owner) - start
                after = pool.activity()
                deferred = after['fixed_reads_deferred'] - before['fixed_reads_deferred']
                busy = after['fixed_reads_inline_busy'] - before['fixed_reads_inline_busy']
                assert deferred >= 48 and deferred + busy == 64, (deferred, busy)
                assert all(after[k] == before[k] for k in (
                    'fixed_reads_inline_unavailable', 'fills', 'window_fills',
                )), (before, after)
                rate = requests / deferred
                if reference is not None:
                    assert deferred == 64 and requests < reference, (requests, reference, deferred)
                if reference_rate is not None:
                    assert rate < reference_rate, (rate, reference_rate, requests, deferred)
                print(json.dumps(dict(direct_requests=64, worker_read_syscalls=requests,
                                      deferred=deferred, busy=busy, syscalls_per_worker_read=rate,
                                      short_frame=short_frame)), flush=True)
        if check_status:
            for _ in range(20):
                released = manifest_stats(pool)
                if released['retained_entries'] == 0:
                    break
                time.sleep(.025)
            assert released == dict(resident, retained_entries=0, retained_bytes=0), released
            assert manifest_stats(pool, check_text=True) == released
            assert manifest_stats(other) == empty
            pool.export()
            pool.mount('reimport', '--read-only')
            assert manifest_stats(pool, check_text=True) == empty
            other.export()
            print(json.dumps(dict(resident=resident, released=released,
                                  reimport_reset=True, sibling_pool_unchanged=True)), flush=True)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    mode = parser.add_mutually_exclusive_group()
    parser.add_argument('--reference', type=int)
    parser.add_argument('--reference-rate', type=float)
    mode.add_argument('--short-frame', action='store_true')
    mode.add_argument('--check-status', action='store_true')
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reference, args.reference_rate, args.check_status, args.short_frame)
