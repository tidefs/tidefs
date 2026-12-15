#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Observe held reads of the same or disjoint ranges on one fixed Pool."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import importlib.util
import json
import mmap
import os
from pathlib import Path
import random
import re
import subprocess as sp
import tempfile
import threading
import time

spec = importlib.util.spec_from_file_location('reference', Path(__file__).with_name('directory-reference.py'))
reference = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reference)
workload = reference.workload
SPAN = 128 << 10
OFFSET = 256 << 10
SEND = re.compile(r'^.*?-(\d+)\s+\[\d+\].*?fuse_request_send: connection (\d+) req (\d+) opcode \d+ \((FUSE_\w+)\)', re.M)


def wait_for(predicate, seconds):
    until = time.monotonic() + seconds
    while not predicate() and time.monotonic() < until:
        time.sleep(.005)
    return predicate()


def read(fd, offset, expected):
    with mmap.mmap(-1, SPAN) as buf:
        assert os.preadv(fd, [buf], offset) == SPAN
        assert buf[:] == expected[offset:offset + SPAN]


def requests(instance, clients):
    raw = (instance / 'trace').read_text()
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    sent = SEND.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(sent), raw[:1024]
    assert len({(c, u) for _, c, u, _ in sent}) == len(sent)
    assert len({c for _, c, _, _ in sent}) == 1, raw[:1024]
    assert all(int(tid) in clients and op == 'FUSE_READ' for tid, _, _, op in sent), sent
    counts = Counter(int(tid) for tid, _, _, _ in sent)
    return [counts[tid] for tid in clients]


def observe(pool, instance, probe, root, body, direct, same):
    gates = [(root / f'arm-{i}', root / f'ready-{i}', root / f'release-{i}') for i in range(2)]
    for tag, (arm, ready, release) in zip(('STALL', 'DISJOINT'), gates):
        os.mkfifo(release, 0o600)
        pool.env.update({f'TIDEFS_TEST_{tag}_ARM': str(arm), f'TIDEFS_TEST_{tag}_READY': str(ready),
                         f'TIDEFS_TEST_{tag}_RELEASE': str(release)})
    pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                    TIDEFS_TEST_STALL_READ='1', TIDEFS_TEST_STALL_SECOND_READ='1')
    pool.mount(root.name, '--read-only', '--active-worker-limit', '3', '--options', 'noatime')
    try:
        with ExitStack() as stack:
            handles = [os.open(pool.mnt / 'large', os.O_RDONLY | (os.O_DIRECT if direct else 0)) for _ in range(2)]
            for fd in handles:
                stack.callback(os.close, fd)
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            releases = [os.open(path, os.O_RDWR | os.O_NONBLOCK) for _, _, path in gates]
            for fd in releases:
                stack.callback(os.close, fd)
            clients = stack.enter_context(ThreadPoolExecutor(max_workers=2))
            event = instance / 'events/fuse/fuse_request_send'
            control = instance / 'tracing_on'
            # Register each thread before releasing it into preadv so the
            # trace only contains reads from the two caller threads.
            start = [threading.Event(), threading.Event()]
            tids = [[], []]

            def caller(i, offset):
                tids[i].append(threading.get_native_id())
                assert start[i].wait(10)
                read(handles[i], offset, body)

            jobs = [clients.submit(caller, i, 0 if i == 0 or same else OFFSET) for i in range(2)]
            released = [False, False]

            def release(i):
                if not released[i]:
                    assert os.write(releases[i], b'g') == 1
                    released[i] = True

            try:
                assert wait_for(lambda: all(tids), 5), tids
                ids = [row[0] for row in tids]
                (event / 'filter').write_text(' || '.join(f'common_pid == {tid}' for tid in ids))
                (instance / 'trace').write_text('')
                control.write_text('1')
                gates[0][0].touch(exist_ok=False)
                start[0].set()
                assert wait_for(lambda: gates[0][1].exists() or jobs[0].done(), 8)
                assert gates[0][1].exists() and not jobs[0].done()
                first = pool.status()['mounted_read_cache']['history']['fixed_reads_pending']
                assert first == 1, first
                gates[1][0].touch(exist_ok=False)
                start[1].set()
                wait_for(lambda: gates[1][1].exists() or jobs[1].done(), .75)
                second_held = gates[1][1].exists()
                pending = None
                if second_held and not direct:
                    pending = pool.status()['mounted_read_cache']['history']['fixed_reads_pending']
                if second_held:
                    release(1)
                    jobs[1].result(timeout=3)
                early = jobs[1].done()
                assert not jobs[0].done()
                before = requests(instance, ids)
            finally:
                for i in range(2):
                    release(i)
                    start[i].set()
            try:
                for job in jobs:
                    job.result(timeout=10)
            finally:
                control.write_text('0')
            after = requests(instance, ids)
            report = pool.status()['mounted_read_cache']
            assert report['history']['fixed_reads_pending'] == report['history']['pending_fills'] == 0, report
            assert before[0] >= 1 and after[0] >= before[0] and after[1] >= before[1], (before, after)
            return dict(independent_member_read=second_held, follower_completed_before_release=early,
                        fuse_reads_while_held=before, fuse_reads_total=after, buffered_pending=pending,
                        owner_deferred=report['activity']['fixed_reads_deferred'],
                        owner_inline_busy=report['activity']['fixed_reads_inline_busy'])
    finally:
        pool.export()


def main(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    roster = Path('/run/tidefs/worker-slots')
    roster.mkdir(mode=0o755)
    (roster / 'limit').write_text('3\n')
    for i in range(3):
        (roster / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='fixed-overlap-', dir=scratch) as root, ExitStack() as stack:
        root = Path(root)
        pool = workload.Pool(cli, root / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(SPAN)
        pool.seed()
        pool.mount('seed-large')
        body = random.Random(420).randbytes(4 * SPAN)
        with (pool.mnt / 'large').open('xb', buffering=0) as writer:
            assert writer.write(body) == len(body)
            os.fsync(writer.fileno())
        pool.export()
        probe = root / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        instance = stack.enter_context(reference.trace_instance())
        cases = ((False, False), (False, True), (True, False), (True, True))
        for seq in range(rounds):
            for direct, same in cases if seq % 2 == 0 else reversed(cases):
                work = root / f'{seq}-{direct}-{same}'
                work.mkdir()
                result = observe(pool, instance, probe, work, body, direct, same)
                print(json.dumps(dict(round=seq, direct=direct, same=same, bytes_per_read=SPAN, **result)), flush=True)
        pool.env.pop('LD_PRELOAD')
        pool.mount('reimport', '--read-only', '--options', 'noatime')
        try:
            assert (pool.mnt / 'large').read_bytes() == body
        finally:
            pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
