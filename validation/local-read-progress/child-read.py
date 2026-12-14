#!/usr/bin/env python3
"""Hold a mounted child's direct read while its receiver handles other requests."""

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
from run import Pool, configure, mounted, require_private_runtime


def main(cli, scratch, mode):
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)

    worker = mode == 'worker'
    read_only = mode == 'read-only-child'
    span = 256 << 10
    offset = 128 << 10
    original = random.Random(570).randbytes(4 * span)
    foreign = random.Random(871).randbytes(len(original))
    hot = random.Random(39).randbytes(4096)
    with tempfile.TemporaryDirectory(prefix='child-direct-', dir=scratch) as work, ExitStack() as stack:
        work = Path(work)
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        child, sibling = work / 'child', work / 'sibling'
        datasets = [(f'{pool.name}/{path.name}', path) for path in (child, sibling)]
        for _, path in datasets:
            path.mkdir()

        def mount_children(ro=False):
            for dataset, path in datasets:
                pool.ctl('filesystem', 'mount', dataset, path, *(['--read-only'] if ro else []))
                assert mounted(path)
                assert bool(os.statvfs(path).f_flag & os.ST_RDONLY) == ro
                assert os.statvfs(path).f_flag & os.ST_NOATIME

        def unmount_children():
            for dataset, path in reversed(datasets):
                pool.ctl('filesystem', 'unmount', dataset)
                assert not mounted(path)

        pool.seed()
        pool.mount('seed-children')
        for dataset, _ in datasets:
            pool.ctl('dataset', 'create', 'filesystem', dataset, '--no-mount')
        mount_children()
        for path, data in ((child / 'direct', original), (sibling / 'direct', foreign), (child / 'hot', hot)):
            with path.open('xb', buffering=0) as writer:
                assert writer.write(data) == len(data)
                os.fsync(writer.fileno())
        unmount_children()
        pool.export()

        arm, ready, release = [work / name for name in ('arm', 'ready', 'release')]
        os.mkfifo(release, 0o600)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_READ='1',
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member), TIDEFS_TEST_STALL_ARM=str(arm),
                        TIDEFS_TEST_STALL_READY=str(ready), TIDEFS_TEST_STALL_RELEASE=str(release))
        if worker:
            pool.env['TIDEFS_TEST_STALL_WORKER'] = 'tidefs-read-'
        limit = '0' if mode == 'without-credit' else '3'
        pool.mount('test-child', '--options', 'noatime', '--active-worker-limit', limit)
        mount_children(read_only)
        expected = original
        with ExitStack() as clients:
            hot_fd = clients.enter_context((child / 'hot').open('rb', buffering=0)).fileno()
            assert os.pread(hot_fd, len(hot), 0) == hot
            assert pool.activity()['fills'] == 1
            os.posix_fadvise(hot_fd, 0, len(hot), os.POSIX_FADV_DONTNEED)
            if worker:
                writer = clients.enter_context((child / 'direct').open('r+b', buffering=0)).fileno()
            direct = os.open(child / 'direct', os.O_RDONLY | os.O_DIRECT)
            clients.callback(os.close, direct)
            gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
            clients.callback(os.close, gate)
            threads = clients.enter_context(ThreadPoolExecutor(max_workers=3))

            def direct_read():
                with mmap.mmap(-1, span) as buf:
                    assert os.preadv(direct, [buf], offset) == span
                    return buf[:]

            def warm():
                start = time.monotonic_ns()
                assert os.pread(hot_fd, len(hot), 0) == hot
                return time.monotonic_ns() - start

            def sibling_read():
                with (sibling / 'direct').open('rb', buffering=0) as handle:
                    assert os.pread(handle.fileno(), span, offset) == foreign[offset:offset + span]

            def check_worker(expected_pending):
                status = pool.status()
                report = status['mounted_read_cache']
                rows = report['datasets'] + report['uncharged_history']
                [row] = [row for row in rows if row['mount_activity']['fixed_reads_deferred']]
                assert row['dataset_id'].replace('-', '') != '0' * 32, row
                assert row['mount_activity']['fixed_reads_deferred'] == report['activity']['fixed_reads_deferred'] == 1
                assert row['mount_history']['fixed_reads_pending'] == report['history']['fixed_reads_pending'] == expected_pending
                manifests = status['mounted_direct_manifest_cache']
                [root] = [row['stats'] for row in manifests['datasets']
                          if row['dataset_id'].replace('-', '') == '0' * 32]
                assert all(n == 0 for n in root.values()), root

            arm.touch(exist_ok=False)
            held = threads.submit(direct_read)
            try:
                deadline = time.monotonic() + 8
                while not ready.exists() and not held.done() and time.monotonic() < deadline:
                    time.sleep(.025)
                assert ready.exists() and not held.done(), (mode, held.done())
                hot_read = threads.submit(warm)
                try:
                    hot_ns = hot_read.result(timeout=1)
                    hit_during_hold = True
                except TimeoutError:
                    hit_during_hold = False
                assert hit_during_hold == worker
                if worker:
                    check_worker(1)
                    threads.submit(sibling_read).result(timeout=3)
                    start = offset + 17
                    patch = b'current child bytes'
                    assert threads.submit(os.pwrite, writer, patch, start).result(timeout=3) == len(patch)
                    expected = original[:start] + patch + original[start + len(patch):]
                assert not held.done(), 'direct reply escaped before the member was released'
            finally:
                assert os.write(gate, b'g') == 1
            assert held.result(timeout=10) == expected[offset:offset + span]
            hot_ns = hot_read.result(timeout=10)
            if worker:
                os.fsync(writer)
                check_worker(0)
            else:
                assert pool.activity()['fixed_reads_deferred'] == 0
        unmount_children()
        pool.export()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reimport', '--read-only')
        mount_children(True)
        assert (child / 'direct').read_bytes() == expected
        assert (sibling / 'direct').read_bytes() == foreign
        unmount_children()
        pool.export()
        print(json.dumps(dict(mode=mode, hit_during_hold=hit_during_hold, hit_ns=hot_ns,
                              exact_reimport=True, sibling_exact=True)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('worker', 'serial', 'without-credit', 'read-only-child'))
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode)
