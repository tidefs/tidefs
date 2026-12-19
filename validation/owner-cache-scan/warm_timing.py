#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Locate time on confirmed buffered TideFS cache hits on a disposable guest."""

import argparse
from bisect import bisect_right
from collections import defaultdict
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
TRACE_LINE = re.compile(r'^\s*.*-(\d+)\s+\[\d+\]\s+\S+\s+([\d.]+): (\w+): (.*)$')
END = re.compile(r'connection (\d+) req (\d+) len (\d+) error (-?\d+)')
SWITCH = re.compile(r'prev_pid=(\d+).* prev_state=(\S+) ==> .* next_pid=(\d+)')
WAKE = re.compile(r' pid=(\d+) ')
STATES = ('running', 'runnable', 'blocked', 'unknown')


def trace_ns(value):
    seconds, fraction = value.split('.')
    assert 6 <= len(fraction) <= 9, value
    return int(seconds) * 10**9 + int(fraction.ljust(9, '0'))


@contextmanager
def tracer(schedule):
    path = INSTANCE_ROOT / f'tidefs-owner-warm-{os.getpid()}'
    path.mkdir()
    try:
        (path / 'tracing_on').write_text('0\n')
        (path / 'trace_clock').write_text('mono\n')
        (path / 'buffer_size_kb').write_text('512\n' if schedule else '128\n')
        events = path / 'events' / 'fuse'
        (events / 'fuse_request_send' / 'filter').write_text(f'common_pid == {os.getpid()} && opcode == 15\n')
        for event in ('fuse_request_send', 'fuse_request_end'):
            (events / event / 'enable').write_text('1\n')
        yield path
    finally:
        path.rmdir()


def task_ids(pid):
    return {int(entry.name) for entry in Path(f'/proc/{pid}/task').iterdir()}


def trace_tasks(path, tids):
    events = path / 'events' / 'sched'
    for event, fields in (('sched_switch', ('prev_pid', 'next_pid')), ('sched_wakeup', ('pid',))):
        expression = ' || '.join(f'{field} == {tid}' for field in fields for tid in sorted(tids))
        (events / event / 'filter').write_text(expression + '\n')
        (events / event / 'enable').write_text('1\n')


@contextmanager
def capture(path):
    (path / 'trace').write_text('')
    (path / 'tracing_on').write_text('1\n')
    try:
        yield
    finally:
        (path / 'tracing_on').write_text('0\n')


def fuse_intervals(trace, app, events=None, *, allow_page_hits=False):
    if events is None:
        events = trace_events(trace)
    entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', trace)
    assert entries and entries[1] == entries[2], 'trace data lost'
    starts = [(trace_ns(t), (c, req)) for t, c, req in SEND.findall(trace)]
    assert len({key for _, key in starts}) == len(starts), starts
    assert len({key[0] for _, key in starts}) <= 1, starts
    keys = {key for _, key in starts}
    ends = {}
    for actor, t, event, details in events:
        if event != 'fuse_request_end':
            continue
        c, req, length, error = END.fullmatch(details).groups()
        key = c, req
        if key in keys:
            assert key not in ends and int(length) == WIDTH + 16 and error == '0', (key, length, error)
            ends[key] = t, actor
    assert ends.keys() == keys, (len(ends), len(keys))
    pairs = [None] * len(app)
    boundaries = [begin - 999 for begin, _ in app]
    for send, key in starts:
        index = bisect_right(boundaries, send) - 1
        assert index >= 0 and pairs[index] is None, (send, key)
        begin, end = app[index]
        finish, actor = ends[key]
        # Some kernels round the trace clock down to microseconds.
        assert max(begin, send) <= finish <= end, (begin, send, finish, end)
        pairs[index] = (max(begin, send), finish, actor)
    assert allow_page_hits or all(pair is not None for pair in pairs), 'missing FUSE READ'
    return pairs


def trace_events(trace):
    return [(int(tid), trace_ns(t), name, details)
            for line in trace.splitlines() if (match := TRACE_LINE.match(line))
            for tid, t, name, details in (match.groups(),)]


def schedule_events(events, tids):
    changes = defaultdict(list)
    for _, t, event, details in events:
        if event == 'sched_switch':
            prev, state, next_tid = SWITCH.search(details).groups()
            if int(prev) in tids:
                changes[int(prev)].append((t, 'preempt' if state.startswith('R') else 'block'))
            if int(next_tid) in tids:
                changes[int(next_tid)].append((t, 'run'))
        if event == 'sched_wakeup':
            tid = int(WAKE.search(details)[1])
            if tid in tids:
                changes[tid].append((t, 'wake'))
    return changes


class Timeline:
    def __init__(self, changes, initial):
        self.times = []
        self.states = [initial]
        for t, change in changes:
            assert not self.times or self.times[-1] <= t, changes
            state = self.states[-1]
            if change == 'run':
                assert state in ('runnable', 'unknown'), (state, change, t)
                state = 'running'
            elif change in ('preempt', 'block'):
                assert state in ('running', 'unknown'), (state, change, t)
                state = 'runnable' if change == 'preempt' else 'blocked'
            else:
                # Wake can race with a switch, or target a thread that is
                # already runnable. Do not double count either case.
                assert change == 'wake'
                if state != 'running':
                    state = 'runnable'
            self.times.append(t)
            self.states.append(state)

    def split(self, begin, end):
        assert begin <= end
        times = dict.fromkeys(STATES, 0)
        index = bisect_right(self.times, begin)
        start = begin
        for i in range(index, len(self.times)):
            t = self.times[i]
            if t >= end:
                break
            times[self.states[i]] += t - start
            start = t
            index = i + 1
        times[self.states[index]] += end - start
        assert sum(times.values()) == end - begin, times
        return times


def scheduled_reads(events, app, pairs, reader, daemon):
    changes = schedule_events(events, daemon | {reader})
    timelines = {tid: Timeline(changes[tid], 'running' if tid == reader else 'unknown')
                 for tid in daemon | {reader}}
    groups = defaultdict(list)
    local = timelines[reader]
    for (begin, end), (send, finish, actor) in zip(app, pairs):
        assert actor in daemon, (actor, daemon)
        total = local.split(begin, end)
        inside = local.split(send, finish)
        outside = {k: total[k] - inside[k] for k in STATES}
        assert not total['unknown'] and all(t >= 0 for t in outside.values()), (total, inside)
        assert sum(outside.values()) == end - begin - (finish - send)
        groups['reader_inside'].append(inside)
        groups['reader_outside'].append(outside)
        # Only attribute this reply's final thread, not every daemon TID.
        groups['reply_thread_inside'].append(timelines[actor].split(send, finish))
    return {name: {k: summary(row[k] for row in samples) for k in STATES}
            for name, samples in groups.items()}


def read_pass(fds, want, indices, *, drop_pages=True, width=WIDTH):
    times = []
    for index in indices:
        fd = fds[index]
        if drop_pages:
            os.posix_fadvise(fd, 0, width, os.POSIX_FADV_DONTNEED)
        start = monotonic_ns()
        got = os.pread(fd, width, 0)
        end = monotonic_ns()
        assert got == want[index], index
        times.append((start, end))
    return times


def sample(pool):
    cache = pool.status()['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), cache
    return cache['activity'], cache['retained_bytes']


def summary(values):
    values = sorted(values)
    return dict(p50_ns=median(values), p95_ns=values[(95 * len(values) - 1) // 100], sum_ns=sum(values))


def measure(pool, root, path, round_index, traced, schedule):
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
        daemon = None
        if traced and schedule:
            daemon = task_ids(pool.owner.pid)
            trace_tasks(path, daemon | {os.getpid()})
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
            trace = (path / 'trace').read_text()
            events = trace_events(trace)
            pairs = fuse_intervals(trace, app, events)
            result.update(fuse=summary(finish - send for send, finish, _ in pairs),
                          outside_fuse=summary(end - start - (finish - send)
                                               for (start, end), (send, finish, _) in zip(app, pairs)))
            if daemon is not None:
                result['scheduler'] = scheduled_reads(events, app, pairs, os.getpid(), daemon)
        print(json.dumps(result), flush=True)


def run(cli, scratch, rounds, schedule):
    scan.require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='owner-warm-', dir=scratch) as work, ExitStack() as stack:
        pool = scan.Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        path = stack.enter_context(tracer(schedule))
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
                    measure(pool, pool.mnt / 'scan', path, round_index, traced, schedule)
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
    parser.add_argument('--schedule', action='store_true',
                        help='also trace scheduling of the reader and the daemon reply thread')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.schedule)
