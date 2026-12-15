#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an exact member operation in one lane while using the other lane."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import json
import mmap
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime

CHUNK = 128 << 10


def wait_for(predicate, seconds, explanation):
    end = time.monotonic() + seconds
    while not predicate():
        if time.monotonic() >= end:
            raise AssertionError(explanation())
        time.sleep(.005)


def sync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def read_exact(pool):
    fd = os.open(pool.file, os.O_RDONLY | os.O_DIRECT)
    try:
        with mmap.mmap(-1, CHUNK) as page:
            assert os.preadv(fd, [page], CHUNK) == CHUNK
            assert page[:] == pool.payload[CHUNK:2 * CHUNK]
    finally:
        os.close(fd)


def durable_write(pool, body):
    # The dirty close posts the reserved append. pwrite itself still uses
    # the native path in the pinned candidate.
    fd = os.open(pool.mnt / 'target', os.O_WRONLY)
    try:
        assert os.pwrite(fd, body, 0) == len(body)
    finally:
        os.close(fd)
    sync(pool.mnt / 'target')
    sync(pool.mnt)


def setup(pool, index):
    pool.payload = hashlib.shake_256(f'dual foreground reader {index}'.encode()).digest(4 * CHUNK)
    with pool.member.open('xb') as f:
        f.truncate(512 << 20)
    pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
    pool.mount('seed', '--options', 'noatime')
    pool.file.write_bytes(pool.payload)
    (pool.mnt / 'target').touch()
    sync(pool.file)
    sync(pool.mnt / 'target')
    sync(pool.mnt)
    pool.export()


def service(stack, directory, binary, workers, log, **extra):
    with log.open('wb') as out:
        proc = sp.Popen([binary, directory, str(workers)], stdout=out, stderr=out,
                        env=dict(os.environ, **extra))
    def stop():
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)
    stack.callback(stop)
    name = 'file-read' if binary.name.endswith('-read') else 'append-write'
    wait_for(lambda: (directory / name).is_socket() or proc.poll() is not None, 3, log.read_text)
    assert proc.poll() is None, log.read_text()
    return proc


def trial(binaries, scratch, hold):
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='dual-foreground-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        endpoint = Path('/run/tidefs/dual')
        endpoint.mkdir(mode=0o700)
        gate, first_held, peer_held = (work / name for name in ('gate', 'first-held', 'peer-held'))
        os.mkfifo(gate, 0o600)
        fd = os.open(gate, os.O_RDWR | os.O_NONBLOCK)
        stack.callback(os.close, fd)
        probe = work / 'hold.so'
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o', probe,
                Path(__file__).with_name('dual-foreground-hold.c'), '-ldl'], check=True, timeout=30)
        a, b = [Pool(binaries / 'tidefsctl', work / key, b's') for key in ('a', 'b')]
        for index, pool in enumerate((a, b)):
            stack.callback(pool.close)
            setup(pool, index)
            pool.env.update(TIDEFS_EXPERIMENT_HOST_FILE_READ=str(endpoint),
                            TIDEFS_EXPERIMENT_HOST_FILE_CLOSE=str(endpoint),
                            TIDEFS_EXPERIMENT_HOST_READ_TRACE='1')
            pool.mount('live', '--options', 'noatime')
            # Warm the receipt envelope without touching the read target.
            (pool.mnt / 'prime').write_bytes(b'prime')
            sync(pool.mnt / 'prime')
            sync(pool.mnt)
        assert a.owner.pid != b.owner.pid
        service_pids = []
        for lane in ('read', 'write'):
            log = work / f'{lane}.log'
            # Both gates name the exact file member. Releasing B while A
            # remains held requires a distinct FIFO, not a shared token.
            selected = a if lane == hold else b
            ready = first_held if lane == hold else peer_held
            release = gate if lane == hold else work / 'peer-gate'
            if lane != hold:
                os.mkfifo(release, 0o600)
                peer_fd = os.open(release, os.O_RDWR | os.O_NONBLOCK)
                stack.callback(os.close, peer_fd)
            hook = {'TIDEFS_TEST_DUAL_READ_MEMBER': str(selected.member)} if lane == 'read' else {
                'LD_PRELOAD': str(probe), 'QA_MEMBER': str(selected.member)}
            proc = service(stack, endpoint, binaries / f'tidefs-host-file-{lane}', 1, log,
                           QA_HELD=str(ready), QA_GATE=str(release), **hook)
            service_pids.append(proc.pid)
        assert len({a.owner.pid, b.owner.pid, *service_pids}) == 4
        writers = {'a': b'a' * 4096 if hold == 'write' else b'',
                   'b': b'b' * 4096 if hold == 'read' else b''}
        def explain():
            return '\n'.join(path.read_text() for path in
                             (a.row / 'live.log', b.row / 'live.log', work / 'read.log', work / 'write.log'))
        with ThreadPoolExecutor(max_workers=2) as clients:
            first = clients.submit(read_exact, a) if hold == 'read' else clients.submit(durable_write, a, writers['a'])
            released = set()
            try:
                wait_for(first_held.exists, 3, explain)
                assert not first.done()
                peer = clients.submit(durable_write, b, writers['b']) if hold == 'read' else clients.submit(read_exact, b)
                wait_for(peer_held.exists, 3, explain)
                assert not first.done() and not peer.done()
                assert os.write(peer_fd, b'+') == 1
                released.add(peer_fd)
                peer.result(timeout=3)
                assert not first.done()
                assert os.write(fd, b'+') == 1
                released.add(fd)
                first.result(timeout=8)
            finally:
                for pending in (peer_fd, fd):
                    if pending not in released:
                        os.write(pending, b'+')
        for key, pool in zip(('a', 'b'), (a, b)):
            pool.kill()
            pool.env.pop('TIDEFS_EXPERIMENT_HOST_FILE_CLOSE')
            pool.env.pop('TIDEFS_EXPERIMENT_HOST_FILE_READ')
            pool.mount('verify', '--read-only')
            assert pool.file.read_bytes() == pool.payload
            assert (pool.mnt / 'target').read_bytes() == writers[key]
            assert (pool.mnt / 'prime').read_bytes() == b'prime'
            pool.export()
        print(json.dumps({'held': hold, 'peer_exact_before_release': True, 'exact_reopen': 2,
                          'read_worker_pid': service_pids[0], 'write_worker_pid': service_pids[1]}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binaries', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('hold', choices=['read', 'write'])
    args = parser.parse_args()
    trial(args.binaries.resolve(strict=True), args.scratch.resolve(strict=True), args.hold)
