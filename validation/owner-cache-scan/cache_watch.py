#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the cache watch consumer across reads, pipe closure and reimport."""

import argparse
from contextlib import contextmanager
from hashlib import file_digest
import json
import os
from pathlib import Path
from select import select
import signal
import subprocess as sp
import tempfile
from time import monotonic_ns

from cache_lifecycle import ACTIVITY_FIELDS, scan, status
from concurrent_warm import tide_mount
from interleaved import advised
from simultaneous import checked_pread

PAYLOAD = b'\x13' * (64 << 10)


def digest(member):
    with member.open('rb') as f:
        return file_digest(f, 'sha256').hexdigest()


def cli_error(cli, args, expected):
    p = sp.run([cli, 'pool', 'status', *args], capture_output=True, text=True, timeout=10)
    assert p.returncode != 0 and not p.stdout and expected in p.stderr, p


@contextmanager
def watch(pool, interval=60, *, cli=None):
    cmd = [cli or pool.cli, 'pool', 'status', pool.name, '--cache-activity-only', '--json', '--watch-ms', str(interval)]
    w = sp.Popen(cmd, env=pool.env, stdout=sp.PIPE, stderr=sp.PIPE)
    try:
        yield w
    finally:
        if w.poll() is None:
            w.kill()
        w.wait(timeout=10)
        w.stdout.close()
        w.stderr.close()


def sample(w, pool, expected):
    return sample_row(w, pool, expected)['mounted_read_cache']['activity']


def read_row(w, pool, expected):
    assert select([w.stdout], [], [], 5)[0], 'status record timed out'
    line = w.stdout.readline(8192)
    assert line.endswith(b'\n'), (w.poll(), line)
    row = json.loads(line)
    assert row['pool_name'] == pool.name and row['cache_only'] and row['activity_only'], row
    assert row['scope'] == 'local-pool' and row['source_classification'] == 'source:live-owner', row
    cache = row['mounted_read_cache']
    assert set(cache) in (set(ACTIVITY_FIELDS), set(ACTIVITY_FIELDS[:-1])), cache
    assert (row['pool_uuid'], cache['import_id']) == expected, row
    timing = row['cache_watch']
    assert 0 < timing['poll_ns'] <= timing['elapsed_ns'], timing
    for name in ('skipped_owner_busy', 'skipped_queue_full'):
        assert type(timing[name]) is int and timing[name] >= 0, timing
    return row, len(line)


def sample_row(w, pool, expected):
    row, _ = read_row(w, pool, expected)
    cache = row['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), row
    assert cache['activity'] is not None, row
    assert row['mounted_getattr_cache']['sampling']['retired_activity_complete'], row
    return row


def identity(pool):
    row = status(pool, activity_only=True)
    assert 'cache_watch' not in row, row
    return row['pool_uuid'], row['mounted_read_cache']['import_id']


def idle_close(pool, key, stock):
    with watch(pool, 4000) as observer:
        first = sample_row(observer, pool, key)
        second = sample_row(observer, pool, key)
        gap = second['cache_watch']['elapsed_ns'] - first['cache_watch']['elapsed_ns']
        assert gap >= 3_900_000_000, (first, second)
        started = monotonic_ns()
        observer.stdout.close()
        if stock:
            try:
                observer.wait(timeout=1)
            except sp.TimeoutExpired:
                pass
            else:
                raise AssertionError('stock watch did not reproduce the shutdown delay')
        assert observer.wait(timeout=5 if stock else 1) == 0
        assert not observer.stderr.read()
        return dict(open_pipe_gap_ns=gap, close_to_exit_ns=monotonic_ns() - started)


def run(cli, scratch, stock_idle_close):
    scan.require_private_runtime()
    scan.configure('one')
    help = sp.run([cli, 'pool', 'status', '--help'], capture_output=True, text=True, check=True, timeout=10)
    assert '--watch-ms' in help.stdout
    cli_error(cli, ['fixture', '--watch-ms', '20', '--json'], '--cache-activity-only')
    cli_error(cli, ['fixture', '--cache-activity-only', '--watch-ms', '20'], '--json')
    for value in ('0', '19', '60001'):
        cli_error(cli, ['fixture', '--cache-activity-only', '--json', '--watch-ms', value], 'invalid value')
    with tempfile.TemporaryDirectory(prefix='cache-watch-check-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'\x13')
        try:
            cli_error(cli, [pool.name, '--cache-activity-only', '--json', '--watch-ms', '20'], 'tidefsctl pool status:')
            pool.seed()
            sealed = digest(pool.member)
            pool.mount('first', '--read-only', '--options', 'noatime')
            first = identity(pool)
            shutdown = idle_close(pool, first, stock_idle_close)
            # Leave time after each reply to stop the watch between polls.
            with watch(pool, 1000) as observer:
                before = sample(observer, pool, first)
                with pool.file.open('rb', buffering=0) as f:
                    advised(f)
                    for _ in range(8):
                        checked_pread(f, PAYLOAD)
                after = None
                for _ in range(16):
                    after = sample(observer, pool, first)
                    if after['hits'] >= before['hits']+7:
                        break
                assert after['fills'] == before['fills']+1 and after['hits'] == before['hits']+7, (before,after)
                # Confirm the client is stopped before replacing the owner.
                observer.send_signal(signal.SIGSTOP)
                try:
                    _, stopped = os.waitpid(observer.pid, os.WUNTRACED)
                    assert os.WIFSTOPPED(stopped), stopped
                    pool.export()
                    pool.mount('successor', '--read-only', '--options', 'noatime')
                    successor = identity(pool)
                    assert successor[0] == first[0] and successor[1] != first[1]
                finally:
                    observer.send_signal(signal.SIGCONT)
                out, err = observer.communicate(timeout=10)
                assert observer.returncode == 1, (observer.returncode, out,err)
                assert b'live Pool cache import changed' in err, (out,err)
                for line in out.splitlines():
                    assert json.loads(line)['mounted_read_cache']['import_id'] == first[1], line
            with watch(pool) as observer:
                sample(observer, pool, successor)
                observer.stdout.close()
                assert observer.wait(timeout=5) == 0, observer.stderr.read()
            with watch(pool) as observer:
                sample(observer, pool, successor)
                pool.export()
                out, err = observer.communicate(timeout=10)
                assert observer.returncode == 1 and err, (out,err)
                for line in out.splitlines():
                    assert json.loads(line)['mounted_read_cache']['import_id'] == successor[1], line
            assert digest(pool.member) == sealed
            with tide_mount(pool, 'final', '--read-only') as mounted:
                assert (mounted / 'payload').read_bytes() == PAYLOAD
            assert digest(pool.member) == sealed
            print(json.dumps(dict(owner_hits=7, fills=1, changed_import_refused=True, exported_refused=True,
                                  pipe_close=True, sealed=sealed, **shutdown)))
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock-idle-close', action='store_true',
                        help='require the old delay between closing the pipe and exiting')
    args = parser.parse_args()
    assert __debug__
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.stock_idle_close)
