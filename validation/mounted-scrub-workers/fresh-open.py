#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check a fresh FUSE open and exact direct READ during a held scrub wave."""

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

VALIDATION = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(VALIDATION / 'mounted-ram-admission'))
from run import Pool, require_private_runtime

CHUNK = 128 << 10
GUARD = hashlib.shake_256(b'fresh scrub READ guard').digest(8 * CHUNK)
CONTENT = hashlib.shake_256(b'fresh scrub wave input').digest(16 * CHUNK)


def member_digest(member):
    with member.open('rb') as raw:
        return hashlib.file_digest(raw, 'sha256').hexdigest()


def fresh_read(path, entered):
    start = time.monotonic()
    entered.set()
    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
    try:
        with mmap.mmap(-1, 2 * CHUNK) as buf:
            assert os.preadv(fd, [buf], 0) == len(buf)
            assert buf[:] == GUARD[:len(buf)]
    finally:
        os.close(fd)
    return round(1000 * (time.monotonic() - start), 3)


def trial(cli, scratch, mode):
    from threading import Event

    require_private_runtime()
    writable = mode == 'writable'
    expect_progress = mode == 'detached'
    with tempfile.TemporaryDirectory(prefix='fresh-scrub-open-', dir=scratch) as root, ExitStack() as stack:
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
        fd = os.open(pool.mnt, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        pool.export()
        before = None if writable else member_digest(pool.member)
        arm, held, release = (work / name for name in ('arm', 'held', 'release'))
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        stack.callback(os.close, gate)
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, VALIDATION / 'local-read-progress' / 'stall.c', '-ldl'], check=True, timeout=30)
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_READ='1',
                        TIDEFS_TEST_STALL_WORKER='tidefs-content-', TIDEFS_TEST_STALL_READ_MIN=str(CHUNK),
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member), TIDEFS_TEST_STALL_ARM=str(arm),
                        TIDEFS_TEST_STALL_READY=str(held), TIDEFS_TEST_STALL_RELEASE=str(release))
        pool.mount('scan', '--options', 'noatime', '--active-worker-limit', '4',
                   *([] if writable else ['--read-only']))
        with ThreadPoolExecutor(max_workers=2) as threads:
            arm.touch(exist_ok=False)
            started = time.monotonic()
            scan = threads.submit(pool.ctl, 'pool', 'scrub', pool.name, '--json')
            try:
                deadline = time.monotonic() + 10
                while not held.exists():
                    assert not scan.done() and pool.owner.poll() is None
                    assert time.monotonic() < deadline, 'scrub did not reach a worker payload read'
                    time.sleep(.005)
                entered = Event()
                read = threads.submit(fresh_read, pool.mnt / 'guard', entered)
                assert entered.wait(1), 'client did not submit the open'
                try:
                    read.result(timeout=2 if expect_progress else .5)
                    read_before_release = True
                except TimeoutError:
                    read_before_release = False
                assert not scan.done(), 'scrub finished before gate release'
            finally:
                assert os.write(gate, b'g') == 1
            open_read_ms = read.result(timeout=10)
            report = json.loads(scan.result(timeout=15))
            assert read_before_release == expect_progress, (mode, open_read_ms, report)
            assert report['pass'] and report['blocks_clean'] == report['blocks_scanned'] == 26, report
            assert not report['repair_attempted'] and not report['repair_writeback'], report
        scan_ms = round(1000 * (time.monotonic() - started), 3)
        pool.kill()
        pool.env.pop('LD_PRELOAD')
        pool.mount('reopen', '--read-only')
        assert (pool.mnt / 'scan').read_bytes() == CONTENT and (pool.mnt / 'guard').read_bytes() == GUARD
        pool.export()
        unchanged = None if writable else member_digest(pool.member) == before
        assert unchanged is not False, 'read-only scrub or reopen changed the member'
        print(json.dumps({'mode': mode, 'read_before_release': read_before_release,
                          'open_read_ms': open_read_ms, 'held_scan_ms': scan_ms,
                          'clean': 26, 'reopen_exact': True, 'member_unchanged': unchanged}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=['detached', 'locked', 'writable'])
    options = parser.parse_args()
    trial(options.cli.resolve(strict=True), options.scratch.resolve(strict=True), options.mode)
