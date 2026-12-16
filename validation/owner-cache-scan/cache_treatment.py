#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a reserved and bypassed mounted cache with and without page-drop advice."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import tempfile

from warm_timing import (HOT, MAX_SCAN, WIDTH, capture, fuse_intervals, read_pass,
                         sample, scan, summary, tracer)

ARMS = (('reserved', True), ('bypassed', True), ('bypassed', False), ('reserved', False))
COUNTERS = ('hits', 'hit_bytes', 'misses', 'fills', 'scan_bypasses', 'evictions', 'hit_probe_ns')


def delta(before, after):
    final, _ = after
    start, _ = before
    result = {k: final[k] - start[k] for k in COUNTERS}
    assert all(v >= 0 for v in result.values()), result
    return result


def verify_charge(status, admission):
    assert status['mounted_cache_host_admission'] == admission, status
    cache = status['mounted_read_cache']
    assert cache['limit_bytes'] == (32 << 20 if admission == 'reserved' else 0), cache
    assert cache['retained_bytes'] == 0, cache


def measure(pool, path, round_index, admission, drop_pages):
    root = pool.mnt / 'scan'
    expected = [scan.data(i) for i in range(HOT + MAX_SCAN)]
    hot = list(range(HOT))
    random.Random(420).shuffle(hot)
    with ExitStack() as stack:
        fds = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0)).fileno()
               for i in range(len(expected))]
        for fd in fds:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        initial = sample(pool)
        for _ in range(3):
            read_pass(fds, expected, hot, drop_pages=drop_pages)
        warmed = sample(pool)
        read_pass(fds, expected, range(HOT, HOT + MAX_SCAN), drop_pages=drop_pages)
        scanned = sample(pool)
        with capture(path):
            app = read_pass(fds, expected, hot, drop_pages=drop_pages)
        followed = sample(pool)
    pairs = fuse_intervals((path / 'trace').read_text(), app, allow_page_hits=True)
    messages = sum(pair is not None for pair in pairs)
    warming = delta(initial, warmed)
    scanning = delta(warmed, scanned)
    returning = delta(scanned, followed)
    assert 0 <= returning['hits'] <= messages <= HOT, (messages, returning)
    charge = warmed[1]
    if admission == 'reserved':
        assert 0 < charge <= 16 << 20 and all(0 <= row[1] <= 16 << 20
                                              for row in (scanned, followed)), (warmed, scanned, followed)
        assert returning['hits'] + returning['misses'] == messages, (messages, returning)
        assert returning['hit_bytes'] == returning['hits'] * WIDTH, returning
        if drop_pages:
            assert charge == scanned[1] == followed[1], (warmed, scanned, followed)
            assert (scanning['hits'], scanning['misses'], scanning['scan_bypasses'],
                    scanning['fills'], scanning['evictions']) == (0, MAX_SCAN, MAX_SCAN, 0, 0), scanning
            assert returning['hits'] == messages, (messages, returning)
            assert not any(returning[k] for k in ('fills', 'evictions')), returning
    else:
        assert initial[1] == charge == scanned[1] == followed[1] == 0
        assert not any(row[k] for row in (warming, scanning, returning)
                       for k in ('hits', 'fills', 'hit_bytes', 'evictions'))
    if drop_pages:
        assert messages == HOT, (messages, returning)
    row = dict(round=round_index, admission=admission, drop_pages=drop_pages, reads=HOT,
               retained_bytes=dict(warmed=charge, scanned=scanned[1], returned=followed[1]),
               fuse_reads=messages, warming=warming, scan=scanning, returning=returning,
               application=summary(end - start for start, end in app))
    if messages:
        row['fuse'] = summary(pair[1] - pair[0] for pair in pairs if pair is not None)
    print(json.dumps(row), flush=True)


def run(cli, scratch, rounds):
    scan.require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    policy = scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='owner-treatment-', dir=scratch) as work, ExitStack() as stack:
        pool = scan.Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        path = stack.enter_context(tracer(False))
        with pool.member.open('xb') as f:
            f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        scan.seed(pool.mnt / 'scan')
        pool.export()
        for round_index in range(rounds):
            shift = round_index % len(ARMS)
            for admission, drop_pages in ARMS[shift:] + ARMS[:shift]:
                # Update only our private policy, with the old Pool exported.
                (policy / 'limit').write_text('1\n' if admission == 'reserved' else '0\n')
                pool.mount(f'round-{round_index}-{admission}-{int(drop_pages)}', '--options', 'noatime')
                try:
                    verify_charge(pool.status(), admission)
                    measure(pool, path, round_index, admission, drop_pages)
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
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
