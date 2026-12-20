#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check watch recovery from a full Linux live-owner connection queue."""

import argparse
from contextlib import contextmanager, ExitStack
import errno
import json
import os
from pathlib import Path
from select import select
import signal
import socket
import tempfile
from time import monotonic

from cache_watch import PAYLOAD, advised, checked_pread, digest, identity, sample, sample_row, scan, tide_mount, watch

INTERVAL = 1000


@contextmanager
def stopped(process):
    process.send_signal(signal.SIGSTOP)
    try:
        _, state = os.waitpid(process.pid, os.WUNTRACED)
        assert os.WIFSTOPPED(state), state
        yield
    finally:
        process.send_signal(signal.SIGCONT)


@contextmanager
def full_queue(pool, *, discovery_slots=0):
    [manifest] = [row for p in Path('/run/tidefs/pools').glob('*/owner.json')
                  if (row := json.loads(p.read_bytes()))['pool_name'] == pool.name]
    # Keep the recovery test independent of a large backlog of client
    # handler threads. The launcher sets this only in its private netns.
    backlog = int(Path('/proc/sys/net/core/somaxconn').read_text())
    assert 1 <= backlog <= 64, 'use a private network namespace with a small somaxconn'
    with stopped(pool.owner), ExitStack() as clients:
        # Linux can queue one extra socket above the listen backlog.
        for count in range(backlog + 2):
            if discovery_slots and count == backlog + 1 - discovery_slots:
                yield count
                return
            conn = clients.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
            conn.setblocking(False)
            result = conn.connect_ex(manifest['socket_path'])
            if result == errno.EAGAIN:
                assert count > 0, 'expected an owned listener queue'
                yield count
                return
            assert result == 0, (count, result)
        raise AssertionError('owned listener queue did not fill')


def startup(cli, scratch, control):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='watch-startup-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'\x13')
        try:
            pool.seed()
            sealed = digest(pool.member)
            pool.mount('first', '--read-only', '--options', 'noatime')
            first = identity(pool)
            manifest = Path('/run/tidefs/pools') / first[0] / 'owner.json'
            assert json.loads(manifest.read_bytes()).get('cache_import_id') == (None if control else first[1])
            with ExitStack() as reader:
                with ExitStack() as paused:
                    # Permit both reachability probes, but refuse the first poll.
                    with full_queue(pool, discovery_slots=2):
                        observer = reader.enter_context(watch(pool, INTERVAL))
                        wait_channel = Path(f'/proc/{observer.pid}/wchan')
                        deadline = monotonic() + 5
                        while True:
                            channel = wait_channel.read_text().strip()
                            if channel == 'hrtimer_nanosleep' or channel.startswith('poll_schedule_timeout'):
                                break
                            assert not select([observer.stdout, observer.stderr], [], [], .01)[0]
                            assert monotonic() < deadline, 'watch did not reach its poll sleep'
                        paused.enter_context(stopped(observer))
                        assert not select([observer.stdout, observer.stderr], [], [], 0)[0]
                    pool.export()
                    pool.mount('successor', '--read-only', '--options', 'noatime')
                    successor = identity(pool)
                    assert successor[0] == first[0] and successor[1] != first[1]
                if control:
                    row = sample_row(observer, pool, successor)
                    assert row['cache_watch']['skipped_queue_full'] >= 1, row
                    observer.stdout.close()
                    assert observer.wait(timeout=5) == 0, observer.stderr.read()
                else:
                    out, err = observer.communicate(timeout=10)
                    assert observer.returncode == 1 and not out, (observer.returncode, out, err)
                    assert b'live Pool cache import changed' in err, err
            assert pool.file.read_bytes() == PAYLOAD
            pool.export()
            assert digest(pool.member) == sealed
            print(json.dumps(dict(initial_queue_gap=True, successor_emitted=control, verified_files=1)))
        finally:
            pool.close()


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='watch-queue-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'\x13')
        try:
            pool.seed()
            sealed = digest(pool.member)
            pool.mount('held-listener', '--read-only', '--options', 'noatime')
            key = identity(pool)
            with watch(pool, INTERVAL) as observer:
                first = sample_row(observer, pool, key)
                before = first['mounted_read_cache']['activity']
                with ExitStack() as held:
                    with stopped(observer):
                        queued = held.enter_context(full_queue(pool))
                    # Longer than two intervals. A full queue is a gap: there
                    # must be no JSON row, error diagnostic, or exit.
                    if select([observer.stdout, observer.stderr], [], [], 2.5)[0]:
                        # The error can reach the pipe before waitpid sees exit.
                        out, err = observer.communicate(timeout=3)
                        raise AssertionError(('watch exited during the full queue', observer.returncode, out, err))
                with advised(pool.file.open('rb', buffering=0)) as f:
                    for _ in range(8):
                        checked_pread(f, PAYLOAD)
                resumed = sample_row(observer, pool, key)
                queue_skips = resumed['cache_watch']['skipped_queue_full'] - first['cache_watch']['skipped_queue_full']
                assert queue_skips >= 2, (first, resumed)
                assert resumed['cache_watch']['skipped_owner_busy'] == first['cache_watch']['skipped_owner_busy']
                elapsed = resumed['cache_watch']['elapsed_ns'] - first['cache_watch']['elapsed_ns']
                assert elapsed >= 2_500_000_000, (elapsed, first, resumed)
                after = resumed['mounted_read_cache']['activity']
                for _ in range(8):
                    if after['hits'] == before['hits'] + 7:
                        break
                    after = sample(observer, pool, key)
                assert after['hits'] == before['hits'] + 7 and after['fills'] == before['fills'] + 1, (before, after)
                pool.export()
                _, err = observer.communicate(timeout=10)
                assert observer.returncode == 1 and b'connect ' in err, (observer.returncode, err)
            with tide_mount(pool, 'pipe-reader', '--read-only'):
                changed = identity(pool)
                assert changed[0] == key[0] and changed[1] != key[1]
                with watch(pool, INTERVAL) as observer:
                    sample(observer, pool, changed)
                    with ExitStack() as held:
                        with stopped(observer):
                            closed_queued = held.enter_context(full_queue(pool))
                            observer.stdout.close()
                        assert observer.wait(timeout=5) == 0, observer.stderr.read()
            assert digest(pool.member) == sealed
            with tide_mount(pool, 'verify', '--read-only'):
                assert pool.file.read_bytes() == PAYLOAD
            assert digest(pool.member) == sealed
            print(json.dumps(dict(queue_slots=queued, closed_pipe_queue_slots=closed_queued,
                                  hits=7, fills=1, export_stopped_watch=True, sealed=sealed,
                                  observed_watch_gap_ns=elapsed, skipped_queue_full=queue_skips)))
        finally:
            pool.close()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--startup', action='store_true')
    p.add_argument('--control', action='store_true')
    a = p.parse_args()
    assert __debug__
    cli, scratch = a.cli.resolve(strict=True), a.scratch.resolve(strict=True)
    if a.startup:
        startup(cli, scratch, a.control)
    else:
        assert not a.control
        run(cli, scratch)
