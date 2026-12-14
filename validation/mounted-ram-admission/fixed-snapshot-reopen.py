#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check warm buffered reopens on an exported read-only Pool snapshot."""

import argparse
from contextlib import contextmanager, ExitStack
import errno
import json
import os
from pathlib import Path
import statistics
import subprocess as sp
import tempfile
import time

from compare import trace_origin, trace_reads
from run import Pool, configure, mounted, require_private_runtime

PAGE = 4096
END = 31 * PAGE + 733
SAVED = b'a' * PAGE + bytes(END - PAGE - 733) + b'z' * 733
LIVE = b'b' * PAGE + bytes(3 * PAGE - PAGE)


@contextmanager
def export_snapshot(pool, label):
    log = pool.row / f'{label}.log'
    with log.open('xb') as f:
        pool.owner = sp.Popen([pool.cli, 'snapshot', 'export', f'{pool.name}@{label}',
                              pool.mnt, '--devices', pool.member], stdin=sp.DEVNULL,
                              stdout=f, stderr=sp.STDOUT, env=pool.env)
    try:
        deadline = time.monotonic() + 30
        while not mounted(pool.mnt):
            assert pool.owner.poll() is None and time.monotonic() < deadline, log.read_text()
            time.sleep(.025)
        flags = os.statvfs(pool.mnt).f_flag
        assert flags & os.ST_RDONLY and flags & os.ST_NOATIME, flags
        assert 'snapshot export: cache host admission reserved' in log.read_text(), log.read_text()
        yield
    finally:
        if mounted(pool.mnt):
            sp.run(['umount', '--no-canonicalize', pool.mnt], check=True, timeout=15)
            assert pool.owner.wait(timeout=30) == 0 and not mounted(pool.mnt), log.read_text()
            pool.owner = None


def reopen(path, expected):
    with path.open('rb', buffering=0) as f:
        n = os.fstat(f.fileno()).st_size
        assert n == len(expected), (n, len(expected))
        data = os.pread(f.fileno(), n + PAGE, 0)
        assert data == expected, (len(data), len(expected))
        assert os.pread(f.fileno(), PAGE, n) == b''


def run(cli, scratch, reads, mode, trace):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='fixed-snapshot-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        with pool.file.open('xb', buffering=0) as f:
            assert os.pwrite(f.fileno(), b'a' * PAGE, 0) == PAGE
            assert os.pwrite(f.fileno(), b'z' * 733, END - 733) == 733
            os.fsync(f.fileno())
        pool.ctl('snapshot', 'create', f'{pool.name}@saved')
        with pool.file.open('r+b', buffering=0) as f:
            assert os.pwrite(f.fileno(), b'b' * PAGE, 0) == PAGE
            f.truncate(len(LIVE))
            os.fsync(f.fileno())
        pool.ctl('snapshot', 'create', f'{pool.name}@newer')
        pool.export()

        with export_snapshot(pool, 'saved'):
            reopen(pool.file, SAVED)
            with trace_origin(pool, trace):
                times = []
                started = time.perf_counter_ns()
                for _ in range(reads):
                    begin = time.perf_counter_ns()
                    reopen(pool.file, SAVED)
                    times.append(time.perf_counter_ns() - begin)
                elapsed = time.perf_counter_ns() - started
            if trace:
                _, fuse_reads, packets = trace_reads(pool)
                assert packets >= reads, packets
                assert (fuse_reads == 0 if mode == 'retained' else fuse_reads >= reads), fuse_reads
                print(json.dumps(dict(phase='warm-trace', reopens=reads, fuse_reads=fuse_reads,
                                      packets=packets)), flush=True)
            else:
                times.sort()
                print(json.dumps(dict(phase='warm-timing', reopens=reads, elapsed_ns=elapsed,
                                      p50_ns=statistics.median(times),
                                      p95_ns=times[(95 * reads - 1) // 100])), flush=True)
            try:
                with pool.file.open('r+b'):
                    raise AssertionError('snapshot export accepted a writer')
            except OSError as error:
                assert error.errno == errno.EROFS, error
            competing = pool.row / 'competitor'
            competing.mkdir()
            refused = sp.run([cli, 'snapshot', 'export', f'{pool.name}@newer', competing,
                              '--devices', pool.member], env=pool.env, stdin=sp.DEVNULL,
                             capture_output=True, text=True, timeout=20)
            assert refused.returncode != 0 and 'is already imported' in refused.stderr, refused
            assert not mounted(competing) and pool.owner.poll() is None
            reopen(pool.file, SAVED)
        with export_snapshot(pool, 'newer'):
            reopen(pool.file, LIVE)
        pool.mount('live', '--read-only')
        reopen(pool.file, LIVE)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=('before', 'retained'))
    parser.add_argument('--reads', type=int, default=64)
    parser.add_argument('--trace', action='store_true', help='count FUSE requests instead of reporting times')
    args = parser.parse_args()
    assert __debug__ and 1 <= args.reads <= 4096
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reads, args.mode, args.trace)
