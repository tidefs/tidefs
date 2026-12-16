#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Locate time on confirmed buffered TideFS cache hits on a disposable guest."""

import argparse
from contextlib import contextmanager, ExitStack, nullcontext
import importlib.util
import json
import os
from pathlib import Path
import random
import re
from statistics import median
import tempfile
from time import monotonic_ns

spec = importlib.util.spec_from_file_location('owner_scan', Path(__file__).with_name('run.py'))
scan = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scan)
HOT, MAX_SCAN, WIDTH = scan.HOT, scan.MAX_SCAN, scan.WIDTH

INSTANCE_ROOT = Path('/sys/kernel/tracing/instances')
SEND = re.compile(r'([\d.]+): fuse_request_send: connection (\d+) req (\d+) opcode 15 \(FUSE_READ\) len \d+')
END = re.compile(r'([\d.]+): fuse_request_end: connection (\d+) req (\d+) len (\d+) error (-?\d+)')


def trace_ns(value):
    seconds, fraction = value.split('.')
    assert 6 <= len(fraction) <= 9, value
    return int(seconds) * 10**9 + int(fraction.ljust(9, '0'))


@contextmanager
def tracer():
    path = INSTANCE_ROOT / f'tidefs-owner-warm-{os.getpid()}'
    path.mkdir()
    try:
        (path / 'tracing_on').write_text('0\n')
        (path / 'trace_clock').write_text('mono\n')
        (path / 'buffer_size_kb').write_text('128\n')
        events = path / 'events' / 'fuse'
        (events / 'fuse_request_send' / 'filter').write_text(f'common_pid == {os.getpid()} && opcode == 15\n')
        for event in ('fuse_request_send', 'fuse_request_end'):
            (events / event / 'enable').write_text('1\n')
        yield path
    finally:
        path.rmdir()


@contextmanager
def capture(path):
    (path / 'trace').write_text('')
    (path / 'tracing_on').write_text('1\n')
    try:
        yield
    finally:
        (path / 'tracing_on').write_text('0\n')


def fuse_intervals(trace, app):
    entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', trace)
    assert entries and entries[1] == entries[2], 'trace data lost'
    starts = [(trace_ns(t), (c, req)) for t, c, req in SEND.findall(trace)]
    assert len(starts) == len(app) and len({key for _, key in starts}) == len(app), starts
    assert len({key[0] for _, key in starts}) == 1, starts
    keys = {key for _, key in starts}
    ends = {}
    for t, c, req, length, error in END.findall(trace):
        key = c, req
        if key in keys:
            assert key not in ends and int(length) == WIDTH + 16 and error == '0', (key, length, error)
            ends[key] = trace_ns(t)
    assert ends.keys() == keys, (len(ends), len(keys))
    pairs = []
    for (begin, end), (send, key) in zip(app, sorted(starts)):
        finish = ends[key]
        # The trace prints timestamps at microsecond precision on some kernels.
        assert begin - 999 <= send <= finish <= end, (begin, send, finish, end)
        pairs.append((finish - send, end - begin - (finish - send)))
    return pairs


def read_pass(fds, want, indices):
    times = []
    for index in indices:
        fd = fds[index]
        os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
        start = monotonic_ns()
        got = os.pread(fd, WIDTH, 0)
        end = monotonic_ns()
        assert got == want[index], index
        times.append((start, end))
    return times


def sample(pool):
    cache = pool.status()['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, retired_activity_complete=True), cache
    return cache['activity'], cache['retained_bytes']


def summary(values):
    values = sorted(values)
    return dict(p50_ns=median(values), p95_ns=values[(95 * len(values) - 1) // 100], sum_ns=sum(values))


def measure(pool, root, path, round_index, traced):
    want = [scan.data(i) for i in range(HOT + MAX_SCAN)]
    with ExitStack() as stack:
        fds = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0)).fileno()
               for i in range(len(want))]
        for fd in fds:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        hot = list(range(HOT))
        random.Random(420).shuffle(hot)
        for _ in range(3):
            read_pass(fds, want, hot)
        before_scan, warm_charge = sample(pool)
        read_pass(fds, want, range(HOT, HOT + MAX_SCAN))
        before, charge = sample(pool)
        assert charge == warm_charge and 0 < charge <= 16 << 20, charge
        assert before['scan_bypasses'] - before_scan['scan_bypasses'] == MAX_SCAN
        assert all(before[k] == before_scan[k] for k in ('hits', 'fills', 'evictions')), before
        with capture(path) if traced else nullcontext():
            app = read_pass(fds, want, hot)
        after, final_charge = sample(pool)
        assert final_charge == charge
        assert after['hits'] - before['hits'] == HOT, (before, after)
        assert after['hit_bytes'] - before['hit_bytes'] == HOT * WIDTH, (before, after)
        assert all(after[k] == before[k] for k in ('misses', 'fills', 'evictions')), (before, after)
        probe_ns = after['hit_probe_ns'] - before['hit_probe_ns']
        application = summary(end - start for start, end in app)
        assert 0 < probe_ns < application['sum_ns'], (probe_ns, application)
        result = dict(round=round_index, traced=traced, reads=HOT, retained_bytes=charge,
                      application=application, owner_probe_sum_ns=probe_ns)
        if traced:
            pairs = fuse_intervals((path / 'trace').read_text(), app)
            result.update(fuse=summary(a for a, _ in pairs), outside_fuse=summary(b for _, b in pairs))
        print(json.dumps(result), flush=True)


def run(cli, scratch, rounds):
    scan.require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='owner-warm-', dir=scratch) as work, ExitStack() as stack:
        pool = scan.Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        path = stack.enter_context(tracer())
        with pool.member.open('xb') as f:
            f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        scan.seed(pool.mnt / 'scan')
        pool.export()
        for round_index in range(rounds):
            for traced in (False, True) if round_index % 2 == 0 else (True, False):
                pool.mount(f'round-{round_index}-{int(traced)}', '--options', 'noatime')
                try:
                    assert sample(pool)[1] == 0
                    measure(pool, pool.mnt / 'scan', path, round_index, traced)
                finally:
                    pool.export()
        pool.mount('verify', '--read-only')
        try:
            for i in range(HOT + MAX_SCAN):
                assert (pool.mnt / 'scan' / f'entry-{i}').read_bytes() == scan.data(i), i
        finally:
            pool.export()
    print(json.dumps(dict(verified_files=HOT + MAX_SCAN)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=6)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
