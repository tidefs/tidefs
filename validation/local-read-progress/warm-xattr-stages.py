#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split warm FUSE xattr calls at the daemon receive and reply boundaries."""

import argparse
from bisect import bisect_left, bisect_right
from collections import defaultdict
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import tempfile
import time

spec = importlib.util.spec_from_file_location('roundtrip', Path(__file__).with_name('warm-xattr-roundtrip.py'))
roundtrip = importlib.util.module_from_spec(spec)
spec.loader.exec_module(roundtrip)
xattr = roundtrip.xattr
workload = roundtrip.workload
EVENT = re.compile(r'^[ \t]*.*?-(\d+)\s+\[\d+\].*?\b(\d+)\.(\d{6,9}):\s+(\w+)(?:: | -> |\()(.*)$', re.M)
REQUEST = re.compile(r'^connection (\d+) req (\d+) (.*)$')
FD = re.compile(r'\bfd: (0x[0-9a-f]+|[0-9]+)\b')
RESULT = re.compile(r'\b(0x[0-9a-f]+)\s*$')
NEXT = re.compile(r'\bnext_pid=(\d+)\b')
CALLS = 256


def in_window(stamps, start, stop):
    return stamps[bisect_left(stamps, start):bisect_right(stamps, stop)]


def stages(raw, calls, caller, channel_fds):
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    assert sizes and sizes[1] == sizes[2], raw[:1024]
    sends, ends = [], {}
    reads, writes = defaultdict(list), defaultdict(list)
    scheduled = []
    for tid, sec, frac, name, extra in EVENT.findall(raw):
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        if name in ('fuse_request_send', 'fuse_request_end'):
            request = REQUEST.fullmatch(extra.strip())
            assert request, extra
            key = request[1], request[2]
            if name == 'fuse_request_send':
                assert int(tid) == caller and 'opcode 22 (FUSE_GETXATTR)' in request[3], extra
                sends.append((stamp, key))
            else:
                assert key not in ends, key
                ends[key] = stamp, tid, request[3]
        elif name in ('sys_exit_read', 'sys_read'):
            result = RESULT.search(extra)
            assert result, extra
            # fuse_in_header (40), fuse_getxattr_in (8), and NUL-terminated key.
            if int(result[1], 16) == 40 + 8 + len(xattr.KEY) + 1:
                reads[tid].append(stamp)
        elif name in ('sys_enter_writev', 'sys_writev'):
            fd = FD.search(extra)
            assert fd, extra
            if int(fd[1], 0) in channel_fds:
                writes[tid].append(stamp)
        elif name == 'sched_switch':
            assert int(NEXT.search(extra)[1]) == caller, extra
            scheduled.append(stamp)
        else:
            raise AssertionError(name)
    assert len(sends) == len(calls) and len({key for _, key in sends}) == len(calls), (len(sends), len(calls))
    samples = defaultdict(list)
    for (sent, key), (start, stop) in zip(sends, calls):
        end, tid, result = ends[key]
        assert result.endswith('error 0'), result
        receipts = in_window(reads[tid], sent, end)
        assert len(receipts) == 1, (key, tid, 'read completions', receipts)
        received, = receipts
        replies = in_window(writes[tid], received, end)
        assert len(replies) == 1, (key, tid, 'reply submissions', replies)
        reply, = replies
        assert start - 1000 <= sent <= received <= reply <= end <= stop + 1000, (key, start, sent, received, reply, end, stop)
        samples['before_send'].append(sent - start)
        samples['send_to_daemon'].append(received - sent)
        samples['daemon_receive_to_reply'].append(reply - received)
        samples['reply_to_completion'].append(end - reply)
        samples['completion_to_return'].append(stop - end)
        caller_resume = in_window(scheduled, end, stop + 1000)
        if caller_resume:
            samples['completion_to_caller_scheduled'].append(caller_resume[0] - end)
    return {name: dict(samples=len(values), **roundtrip.summarize(values)) for name, values in samples.items()}


def trace_filters(events, pool, caller):
    owner = Path('/proc') / str(pool.status()['pid'])
    tids = sorted(int(p.name) for p in (owner / 'task').iterdir())
    fds = {int(p.name) for p in (owner / 'fd').iterdir() if p.is_symlink() and os.readlink(p) == '/dev/fuse'}
    assert tids and fds, (owner, tids, fds)
    daemon = ' || '.join(f'common_pid == {tid}' for tid in tids)
    fd_filter = ' || '.join(f'fd == {fd}' for fd in sorted(fds))
    filters = {
        'fuse/fuse_request_send': f'common_pid == {caller}',
        'fuse/fuse_request_end': daemon,
        'syscalls/sys_exit_read': daemon,
        'syscalls/sys_enter_writev': f'({daemon}) && ({fd_filter})',
        'sched/sched_switch': f'next_pid == {caller}',
    }
    for name, condition in filters.items():
        (events / name / 'filter').write_text(condition)
        (events / name / 'enable').write_text('1')
    return fds


def main(cli, scratch, rounds):
    workload.require_private_runtime()
    workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='warm-xattr-stages-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        xattr.seed(pool.mnt)
        pool.export()
        pool.mount('fixed', '--read-only', '--options', 'noatime')
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        paths = [pool.mnt / 'attrs' / str(i) for i in range(xattr.HOT)]
        wants = [xattr.expected(i) for i in range(len(paths))]
        opened = [stack.enter_context(path.open('rb', buffering=0)) for path in paths]
        fds = [file.fileno() for file in opened]
        for targets in (paths, fds):
            for i, target in enumerate(targets):
                assert os.getxattr(target, xattr.KEY) == wants[i]
        caller = os.getpid()
        trace = roundtrip.TRACE / f'tidefs-xattr-stages-{caller}'
        trace.mkdir()
        stack.callback(trace.rmdir)
        control = trace / 'tracing_on'
        control.write_text('0')
        (trace / 'trace_clock').write_text('mono')
        assert '[mono]' in (trace / 'trace_clock').read_text()
        channel_fds = trace_filters(trace / 'events', pool, caller)

        for seq in range(rounds):
            for descriptor in ((False, True) if seq % 2 == 0 else (True, False)):
                targets = fds if descriptor else paths
                for traced in ((False, True) if (seq + descriptor) % 2 == 0 else (True, False)):
                    initial, _ = xattr.tide_stats(pool, True)
                    (trace / 'trace').write_text('')
                    calls = []
                    if traced:
                        control.write_text('1')
                    try:
                        for n in range(CALLS):
                            i = n % len(targets)
                            target = targets[i]
                            start = time.monotonic_ns()
                            got = os.getxattr(target, xattr.KEY)
                            stop = time.monotonic_ns()
                            assert got == wants[i], i
                            calls.append((start, stop))
                    finally:
                        control.write_text('0')
                    final, gauges = xattr.tide_stats(pool, True)
                    assert tuple(final[k] - initial[k] for k in ('hits', 'misses')) == (CALLS, 0), (initial, final)
                    row = dict(round=seq, descriptor=descriptor, traced=traced, requests=CALLS,
                               syscall=roundtrip.summarize([b - a for a, b in calls]), **gauges)
                    if traced:
                        raw = (trace / 'trace').read_text()
                        row['stages'] = stages(raw, calls, caller, channel_fds)
                    print(json.dumps(row), flush=True)
        for file in opened:
            file.close()
        pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = p.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
