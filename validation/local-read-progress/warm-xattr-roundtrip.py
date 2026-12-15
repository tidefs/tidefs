#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Pair warm pathname getxattr calls with their Linux FUSE round trips."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import statistics
import tempfile
import time

spec = importlib.util.spec_from_file_location('xattr', Path(__file__).with_name('xattr-scan-reference.py'))
xattr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(xattr)
workload = xattr.workload
TRACE = Path('/sys/kernel/tracing/instances')
EVENT = re.compile(r'\b(\d+)\.(\d{6,9}): fuse_request_(send|end): connection (\d+) req (\d+) (.*)')
CALLS = 256


def summarize(values):
    ordered = sorted(values)
    return {'p50_ns': statistics.median(ordered), 'p95_ns': ordered[(95 * len(ordered) - 1) // 100]}


def pair(raw, calls):
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    assert sizes and sizes[1] == sizes[2], raw[:1024]
    sends, ends = [], {}
    for seconds, fraction, kind, connection, unique, extra in EVENT.findall(raw):
        ns = int(seconds) * 10**9 + int(fraction.ljust(9, '0'))
        key = connection, unique
        if kind == 'send':
            assert 'opcode 22 (FUSE_GETXATTR)' in extra, extra
            sends.append((key, ns))
        else:
            assert key not in ends, key
            ends[key] = ns, extra
    assert len(sends) == len(calls), (len(sends), len(calls))
    assert len({key for key, _ in sends}) == len(sends)
    roundtrips, outside = [], []
    for (key, sent), (start, stop) in zip(sends, calls):
        end, extra = ends[key]
        assert extra.endswith('error 0'), extra
        # tracefs prints at least microseconds, while the caller records ns.
        assert start - 1000 <= sent <= end <= stop + 1000, (key, start, sent, end, stop)
        duration = end - sent
        roundtrips.append(duration)
        outside.append(stop - start - duration)
    return roundtrips, outside


def main(cli, scratch, rounds):
    workload.require_private_runtime()
    policy = workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='warm-xattr-roundtrip-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        xattr.seed(pool.mnt)
        pool.export()
        trace = TRACE / f'tidefs-xattr-roundtrip-{os.getpid()}'
        trace.mkdir()
        stack.callback(trace.rmdir)
        control = trace / 'tracing_on'
        control.write_text('0')
        (trace / 'trace_clock').write_text('mono')
        assert '[mono]' in (trace / 'trace_clock').read_text()
        events = trace / 'events/fuse'
        (events / 'fuse_request_send/filter').write_text(f'common_pid == {os.getpid()}')
        for name in ('send', 'end'):
            (events / f'fuse_request_{name}/enable').write_text('1')

        for seq in range(rounds):
            for admitted in ((True, False) if seq % 2 == 0 else (False, True)):
                (policy / 'limit').write_text('1\n' if admitted else '0\n')
                pool.mount(f'{seq}-{admitted}', '--read-only', '--options', 'noatime')
                assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                paths = [(pool.mnt / 'attrs' / str(i), xattr.expected(i)) for i in range(xattr.HOT)]
                for _ in range(2):
                    for path, want in paths:
                        assert os.getxattr(path, xattr.KEY) == want
                for traced in ((False, True) if seq % 2 == 0 else (True, False)):
                    initial, _ = xattr.tide_stats(pool, admitted)
                    (trace / 'trace').write_text('')
                    calls = []
                    if traced:
                        control.write_text('1')
                    try:
                        for i in range(CALLS):
                            path, want = paths[i % len(paths)]
                            start = time.monotonic_ns()
                            got = os.getxattr(path, xattr.KEY)
                            stop = time.monotonic_ns()
                            assert got == want, i
                            calls.append((start, stop))
                    finally:
                        control.write_text('0')
                    final, gauges = xattr.tide_stats(pool, admitted)
                    hits, misses = (final[k] - initial[k] for k in ('hits', 'misses'))
                    assert (hits, misses) == ((CALLS, 0) if admitted else (0, CALLS)), (hits, misses)
                    result = dict(round=seq, admitted=admitted, traced=traced, requests=CALLS,
                                  hits=hits, misses=misses, syscall=summarize([b - a for a, b in calls]), **gauges)
                    if traced:
                        roundtrips, outside = pair((trace / 'trace').read_text(), calls)
                        result['fuse'] = summarize(roundtrips)
                        result['outside_fuse'] = summarize(outside)
                        result['fuse_fraction'] = statistics.median(
                            duration / (b - a) for duration, (a, b) in zip(roundtrips, calls))
                    print(json.dumps(result), flush=True)
                pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = p.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
