#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Locate a writable FUSE READ wait after its payload transfers."""

import argparse
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from contextlib import ExitStack
import errno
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
DATA = hashlib.shake_256(b'fixed writable completion witness').digest(8 * CHUNK)
SLICE = DATA[CHUNK:3 * CHUNK]


def wait_for(test, owner, what):
    end = time.monotonic() + 8
    while not (result := test()):
        assert owner.poll() is None and time.monotonic() < end, what
        time.sleep(.005)
    return result


def read_exact(fd):
    with mmap.mmap(-1, len(SLICE)) as buf:
        assert os.preadv(fd, [buf], CHUNK) == len(SLICE)
        assert buf[:] == SLICE


def trial(cli, scratch, mode):
    hold_sync = mode != 'free'
    fail_sync = mode == 'failed'
    prime_receipts = os.environ.get('TIDEFS_TEST_PRIME_READ_RECEIPTS') == '1'
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='writable-read-reply-', dir=scratch) as root, ExitStack() as cleanup:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        cleanup.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        with pool.member.open('xb') as f:
            f.truncate(256 << 20)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        cold = pool.mnt / 'direct-source'
        sibling = pool.mnt / 'sibling'
        for path, data in ((cold, DATA), (sibling, b'seed')):
            with path.open('xb', buffering=0) as writer:
                assert writer.write(data) == len(data)
                os.fsync(writer.fileno())
        directory = os.open(pool.mnt, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        pool.export()
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        gates = {}
        for prefix, token in (('STALL', 'read'), ('SYNC', 'sync')):
            arm, ready, release = (work / f'{token}-{key}' for key in ('arm', 'ready', 'release'))
            os.mkfifo(release, 0o600)
            fd = os.open(release, os.O_RDWR | os.O_NONBLOCK)
            cleanup.callback(os.close, fd)
            gates[token] = arm, ready, fd
            pool.env.update({f'TIDEFS_TEST_{prefix}_{key}': str(path)
                             for key, path in zip(('ARM', 'READY', 'RELEASE'), (arm, ready, release))})
        transfers = work / 'completed-payload-reads'
        pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_READ='1',
                        TIDEFS_TEST_STALL_FIRST_WORKER='tidefs-read-',
                        TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                        TIDEFS_TEST_FIXED_REPLY_TRANSFERS=str(transfers))
        if fail_sync:
            pool.env.update(TIDEFS_TEST_STALL_FAIL_SYNC='1')
        pool.mount('writable', '--options', 'noatime', '--active-worker-limit', '3')
        if prime_receipts:
            with (pool.mnt / 'primer').open('xb', buffering=0) as primer:
                assert primer.write(b'prior durable mutation') == 22
                os.fsync(primer.fileno())

        def close_checked(handle):
            try:
                os.close(handle)
            except OSError as error:
                assert fail_sync and error.errno == errno.EIO, error

        with ExitStack() as readers:
            writer = os.open(sibling, os.O_RDWR)
            readers.callback(close_checked, writer)
            fd = os.open(cold, os.O_RDONLY | os.O_DIRECT)
            readers.callback(close_checked, fd)
            pool.env.pop('LD_PRELOAD')  # CLI helpers do not participate in the mount gates.
            read_arm, read_ready, read_gate = gates['read']
            sync_arm, sync_ready, sync_gate = gates['sync']
            if hold_sync:
                sync_arm.touch(exist_ok=False)

            def sync_sibling():
                assert os.pwrite(writer, b'sync', 0) == 4
                try:
                    os.fsync(writer)
                except OSError as error:
                    assert fail_sync and error.errno == errno.EIO, error
                    return error.errno
                assert not fail_sync
                return 0

            def payload_reads():
                if not transfers.exists():
                    return None
                rows = [tuple(map(int, row.split())) for row in transfers.read_text().splitlines()]
                return rows if len(rows) >= 2 else None

            with ThreadPoolExecutor(max_workers=2) as clients:
                read_arm.touch(exist_ok=False)
                read = clients.submit(read_exact, fd)
                sync = None
                read_released = False
                sync_released = False
                try:
                    wait_for(read_ready.exists, pool.owner, 'no deferred payload worker reached the read gate')
                    assert not read.done()
                    if hold_sync:
                        sync = clients.submit(sync_sibling)
                        wait_for(sync_ready.exists, pool.owner, 'sibling did not reach member sync while the read was held')
                        assert not sync.done()
                    if fail_sync:
                        assert os.write(sync_gate, b'e') == 1
                        sync_released = True
                        assert sync.result(timeout=8) == errno.EIO
                    assert os.write(read_gate, b'g') == 1
                    read_released = True
                    completed = wait_for(payload_reads, pool.owner, 'both payload transfers did not finish')
                    assert len(completed) == 2 and all(count >= CHUNK for _, count in completed), completed
                    wait_channel = None
                    if mode == 'held':
                        task, = {tid for tid, _ in completed}
                        wchan = Path(f'/proc/{pool.owner.pid}/task/{task}/wchan')
                        def blocked_worker():
                            state = wchan.read_text().strip()
                            return state if 'futex' in state else None

                        wait_channel = wait_for(blocked_worker, pool.owner, 'read worker did not reach a futex')
                        try:
                            read.result(timeout=.5)
                        except TimeoutError:
                            pass
                        else:
                            raise AssertionError('read replied during the held member sync')
                        assert not sync.done()
                    else:
                        read.result(timeout=3)
                        if mode == 'independent':
                            assert not sync.done()
                finally:
                    if not read_released:
                        os.write(read_gate, b'g')
                    if hold_sync and not sync_released:
                        os.write(sync_gate, b'g')
                read.result(timeout=10)
                if sync is not None:
                    sync.result(timeout=10)
                if fail_sync:
                    try:
                        os.fsync(writer)
                    except OSError as error:
                        assert error.errno == errno.EIO, error
                    else:
                        raise AssertionError('failed receipt barrier must refuse retry on the live owner')
                if os.environ.get('TIDEFS_TEST_TRACE_READ_GATE'):
                    before, after = (pool.row / 'writable.log').read_text().split('read completion gate:', 1)
                    if prime_receipts:
                        assert before.count('ReservationPending') == 1, before
                        assert 'ReservationPending' not in after, after
                    else:
                        assert before.count('ReservationPending') == 0, before
                        assert after.count('ReservationPending') == 1, after
                    print(before + 'read completion gate:' + after, flush=True)
        cache = pool.status()['mounted_read_cache']
        assert cache['activity']['fixed_reads_deferred'] == 1, cache
        assert cache['history']['fixed_reads_pending'] == 0, cache
        pool.kill()
        pool.mount('reopen', '--read-only')
        assert cold.read_bytes() == DATA
        assert sibling.read_bytes() == (b'sync' if hold_sync and not fail_sync else b'seed')
        if prime_receipts:
            assert (pool.mnt / 'primer').read_bytes() == b'prior durable mutation'
        pool.export()
        print(json.dumps({'mode': mode, 'primed_receipts': prime_receipts, 'sync_retry_eio': fail_sync, 'payload_reads': completed, 'post_read_wait': wait_channel,
                          'read_before_sync_release': mode in ('free', 'independent'), 'exact_reopen': True}), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('sync', choices=['free', 'held', 'independent', 'failed'])
    options = parser.parse_args()
    trial(options.cli.resolve(strict=True), options.scratch.resolve(strict=True), options.sync)
