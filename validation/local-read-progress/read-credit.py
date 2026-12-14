#!/usr/bin/env python3
"""Check fixed-read credit attribution across two live Pools."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import fcntl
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

OFFSET = 128 << 10
SIZE = 256 << 10
DETAILS = ('pool_credit', 'host_credit', 'unconfigured')


def check(pool, *, pending=0, deferred=0, reason=None):
    report = pool.status()['mounted_read_cache']
    expected = dict(fixed_reads_deferred=deferred, fixed_reads_inline_busy=0,
                    fixed_reads_inline_unavailable=int(reason is not None))
    expected.update({f'fixed_reads_inline_{key}': int(key == reason) for key in DETAILS})
    assert {k: report['activity'][k] for k in expected} == expected, report['activity']
    assert report['history']['fixed_reads_pending'] == pending
    if deferred or reason:
        [row] = report['datasets'] + report['uncharged_history']
        assert row['dataset_id'].replace('-', '') == '0' * 32, row
        assert {k: row['mount_activity'][k] for k in expected} == expected, row
        assert row['mount_history']['fixed_reads_pending'] == pending
    lines = [line.strip() for line in pool.status(text=True).splitlines()]
    fields = {f'{key}={value}' for key, value in expected.items()}
    assert any(line.startswith('activity since import:') and fields <= set(line.split()) for line in lines), lines
    if deferred or reason:
        assert any(fields <= set(line.split()) for line in lines
                   if line.startswith('uncharged activity ') or ', active mounts:' in line), lines
    return {k: report['activity'][k] for k in expected}


def seed(pool, byte):
    pool.seed()
    pool.mount('seed-large')
    data = random.Random(byte).randbytes(4 * SIZE)
    with (pool.mnt / 'large').open('xb', buffering=0) as writer:
        assert writer.write(data) == len(data)
        os.fsync(writer.fileno())
    pool.export()
    return data


def read(fd, expected):
    with mmap.mmap(-1, SIZE) as buf:
        assert os.preadv(fd, [buf], OFFSET) == SIZE
        assert buf[:] == expected[OFFSET:OFFSET + SIZE]


def main(cli, scratch):
    require_private_runtime()
    configure('two')
    roster = Path('/run/tidefs/worker-slots')
    roster.mkdir(mode=0o755)
    (roster / 'limit').write_text('2\n')
    optional, last = (roster / f'slot-{i}' for i in range(2))
    optional.touch(exist_ok=False)
    last.touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='read-credit-', dir=scratch) as root, ExitStack() as stack:
        root = Path(root)
        a, b = [Pool(cli, root / name, name.encode()) for name in ('a', 'b')]
        stack.callback(a.close)
        stack.callback(b.close)
        original_a, original_b = seed(a, 801), seed(b, 804)
        arm, ready, release = [root / name for name in ('arm', 'ready', 'release')]
        os.mkfifo(release, 0o600)
        probe = root / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        a.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_READ='1', TIDEFS_TEST_STALL_WORKER='tidefs-read-',
                     TIDEFS_TEST_STALL_MEMBER=str(a.member), TIDEFS_TEST_STALL_ARM=str(arm),
                     TIDEFS_TEST_STALL_READY=str(ready), TIDEFS_TEST_STALL_RELEASE=str(release))
        policy = ('--read-only', '--options', 'noatime')
        a.mount('hold', *policy, '--active-worker-limit', '2')
        b.mount('contended', *policy, '--active-worker-limit', '2')
        with ExitStack() as handles:
            fd_a, fd_b = [os.open(pool.mnt / 'large', os.O_RDONLY | os.O_DIRECT) for pool in (a, b)]
            for fd in (fd_a, fd_b):
                handles.callback(os.close, fd)
            gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
            handles.callback(os.close, gate)
            workers = handles.enter_context(ThreadPoolExecutor(max_workers=2))
            arm.touch(exist_ok=False)
            held = workers.submit(read, fd_a, original_a)
            try:
                deadline = time.monotonic() + 8
                while not ready.exists() and not held.done() and time.monotonic() < deadline:
                    time.sleep(.025)
                assert ready.exists() and not held.done()
                with last.open('rb') as slot:
                    fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
                check(a, pending=1, deferred=1)
                check(b)
                workers.submit(read, fd_b, original_b).result(timeout=3)
                assert not held.done()
                host = check(b, reason='host_credit')
                check(a, pending=1, deferred=1)
            finally:
                assert os.write(gate, b'g') == 1
            held.result(timeout=10)
            check(a, deferred=1)
            read(fd_b, original_b)
            check(b, deferred=1, reason='host_credit')
        a.export()
        b.export()
        b.mount('pool-credit', *policy, '--active-worker-limit', '0')
        with ExitStack() as handles:
            fd = os.open(b.mnt / 'large', os.O_RDONLY | os.O_DIRECT)
            handles.callback(os.close, fd)
            read(fd, original_b)
        local = check(b, reason='pool_credit')
        b.export()
        b.mount('no-pool-policy', *policy)
        with ExitStack() as handles:
            fd = os.open(b.mnt / 'large', os.O_RDONLY | os.O_DIRECT)
            handles.callback(os.close, fd)
            read(fd, original_b)
        absent = check(b, reason='unconfigured')
        b.export()
        print(json.dumps(dict(host=host, pool=local, unconfigured=absent, exact=True,
                              deferred_after_release=True, reserved_slot_free=True)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True))
