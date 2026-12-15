#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check a preopened direct READ during a held mounted scrub wave."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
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
from run import Pool, configure, require_private_runtime

CHUNK = 128 << 10
GUARD = hashlib.shake_256(b'scrub-pin direct guard').digest(8 * CHUNK)
CONTENT = hashlib.shake_256(b'scrub-pin wave input').digest(16 * CHUNK)


def check_direct(fd, expected):
    with mmap.mmap(-1, len(expected)) as output:
        assert os.preadv(fd, [output], 0) == len(expected)
        assert output[:] == expected


def trial(cli, scratch, share):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='scrub-pin-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        for path, data in ((pool.mnt / 'scan', CONTENT), (pool.mnt / 'guard', GUARD)):
            with path.open('xb', buffering=0) as f:
                assert f.write(data) == len(data)
                os.fsync(f.fileno())
        directory = os.open(pool.mnt, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        pool.export()
        arm, held, release = (work / name for name in ('arm', 'held', 'release'))
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        stack.callback(os.close, gate)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_READ='1',
                        TIDEFS_TEST_STALL_WORKER='tidefs-content-', TIDEFS_TEST_STALL_READ_MIN=str(CHUNK),
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member), TIDEFS_TEST_STALL_ARM=str(arm),
                        TIDEFS_TEST_STALL_READY=str(held), TIDEFS_TEST_STALL_RELEASE=str(release))
        pool.mount('writable', '--options', 'noatime', '--active-worker-limit', '4')
        fd = os.open(pool.mnt / 'guard', os.O_RDONLY | os.O_DIRECT)
        try:
            with ThreadPoolExecutor(max_workers=2) as threads:
                arm.touch(exist_ok=False)
                scan = threads.submit(pool.ctl, 'pool', 'scrub', pool.name, '--json')
                try:
                    deadline = time.monotonic() + 10
                    while not held.exists():
                        assert not scan.done() and pool.owner.poll() is None
                        assert time.monotonic() < deadline, 'scrub did not reach a worker payload read'
                        time.sleep(.005)
                    read = threads.submit(check_direct, fd, GUARD[:2*CHUNK])
                    if share:
                        read.result(timeout=2)
                    else:
                        try:
                            read.result(timeout=.5)
                        except TimeoutError:
                            pass
                        else:
                            raise AssertionError('exclusive control returned before release')
                    assert not scan.done()
                finally:
                    assert os.write(gate, b'g') == 1
                read.result(timeout=10)
                report = json.loads(scan.result(timeout=15))
                assert report['pass'] and report['blocks_clean'] == report['blocks_scanned'] == 26, report
                assert not report['repair_attempted'] and not report['repair_writeback'], report
        finally:
            os.close(fd)
        pool.kill()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reopen', '--read-only')
        assert (pool.mnt / 'scan').read_bytes() == CONTENT and (pool.mnt / 'guard').read_bytes() == GUARD
        pool.export()
        print(json.dumps({'shared': share, 'read_before_release': share, 'clean': 26, 'reopen_exact': True}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('pin', choices=['shared', 'exclusive'])
    options = parser.parse_args()
    trial(options.cli.resolve(strict=True), options.scratch.resolve(strict=True), options.pin == 'shared')
