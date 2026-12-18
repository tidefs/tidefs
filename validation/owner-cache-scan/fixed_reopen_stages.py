#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute warm fixed-mount reopens to app calls and FUSE requests."""

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
from contextlib import ExitStack, contextmanager, nullcontext
import json
import os
from pathlib import Path
import random
import re
import subprocess as sp
import tempfile
from time import monotonic_ns, sleep

from concurrent_warm import cpu_steal, seed, tide_mount
from fixed_remount_timing import sample, tide_remount, verify
from warm_read_delivery import stage
from warm_timing import capture, scan, schedule_events, summary, Timeline, tracer, trace_tasks, WIDTH

FILES = 32
SEND = re.compile(r'^opcode \d+ \((FUSE_\w+)\) len (\d+)$')
END = re.compile(r'^len \d+ error (-?\d+)$')
PROBES = {'FUSE_OPEN': 'dispatch_open_entry', 'FUSE_RELEASE': 'dispatch_release'}


def attribute(raw, calls, held, channels=None, scheduler=False, defer_close=False):
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    events = stage.EVENT.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(events), raw[:1024]
    sends, ends, lengths = {}, {}, {}
    reads, writes, probes, completions = (defaultdict(list) for _ in range(4))
    read_entries = {}
    schedules = []
    for tid, sec, frac, name, extra in events:
        tid = int(tid)
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        if scheduler and name in ('sched_switch', 'sched_wakeup'):
            schedules.append((tid, stamp, name, extra))
            continue
        if channels is not None:
            if name == 'sys_enter_read' or (name == 'sys_read' and stage.FD.search(extra)):
                assert int(stage.FD.search(extra)[1], 0) in channels, extra
                assert tid not in read_entries, (tid, extra)
                read_entries[tid] = stamp
                continue
            if name in ('sys_exit_read', 'sys_read'):
                result = int(stage.RESULT.search(extra)[1], 16)
                reads[tid].append((stamp, result, read_entries.pop(tid, None)))
                continue
            if name in ('sys_enter_writev', 'sys_writev'):
                assert int(stage.FD.search(extra)[1], 0) in channels, extra
                writes[tid].append(stamp)
                continue
            if name in PROBES.values() or name.removesuffix('_return') in PROBES.values():
                probes[tid, name].append(stamp)
                continue
        conn, unique, details = stage.REQUEST.fullmatch(extra.strip()).groups()
        key = conn, unique
        if name == 'fuse_request_send':
            assert key not in sends, key
            send = SEND.fullmatch(details)
            sends[key] = stamp, send[1], tid
            lengths[key] = int(send[2])
        else:
            assert name == 'fuse_request_end' and key not in ends, (name, key)
            ends[key] = stamp, int(END.fullmatch(details)[1])
            completions[tid].append((stamp, key))
    connections = {key[0] for key, (_, _, tid) in sends.items() if tid == os.getpid()}
    assert len(connections) == (0 if held else 1), sends
    starts = [start for _, start, _ in calls]
    closes = [(start, stop) for kind, start, stop in calls if kind == 'close']
    receive = defaultdict(list)
    operations, matched = Counter(), Counter()
    releases = []
    wait = defaultdict(list)
    for key, (sent, opcode, tid) in sends.items():
        if key[0] not in connections:
            continue
        operations[opcode] += 1
        if opcode == 'FUSE_RELEASE':
            releases.append((sent, key))
            continue
        assert tid == os.getpid(), (tid, opcode)
        i = bisect_right(starts, sent + 999) - 1
        kind, start, stop = calls[i]
        end, error = ends[key]
        assert i >= 0 and start - 999 <= sent <= end <= stop + 999 and not error, (kind, opcode, key)
        wait[i].append((max(start, sent), min(end, stop)))
        matched[f'{kind}:{opcode}'] += 1
        receive[opcode].append(end - sent)
    synchronous_ns = {}
    for kind in sorted(set(k for k, _, _ in calls)):
        total = 0
        for i, (k, _, _) in enumerate(calls):
            if k != kind:
                continue
            last = 0
            for sent, end in sorted(wait[i]):
                total += max(0, end - max(sent, last))
                last = max(last, end)
        synchronous_ns[kind] = total
    assert operations['FUSE_READ'] == 0 and operations['FUSE_OPEN'] == len(closes)
    if defer_close:
        assert operations['FUSE_FLUSH'] == 0, operations
    assert matched['open:FUSE_OPEN'] == len(closes), matched
    assert len(releases) == len(closes), (len(releases), len(closes), operations)
    if defer_close:
        last_read = max(stop for kind, _, stop in calls if kind == 'pread')
        assert last_read <= closes[0][0]
        # A burst of closes can send RELEASE after the syscall returns. Do
        # not pair closes and releases by order in the batch-end arm.
        for i, (sent, _) in enumerate(sorted(releases)):
            assert closes[i][0] <= sent + 999, (i, sent, closes[i])
        after_close = None
    else:
        after_close = 0
        for (sent, key), (start, stop) in zip(sorted(releases), closes, strict=True):
            assert start - 999 <= sent <= stop + 999, (sent, start, stop, key)
            if key in ends:
                end, error = ends[key]
                assert not error, key
                after_close += end > stop + 999
    completed = sum(key in ends for _, key in releases)
    result = dict(opcodes=dict(operations), matched=dict(matched), synchronous_ns=synchronous_ns,
                  request_ns={op: summary(values) for op, values in receive.items()},
                  release_complete=completed, release_after_close=after_close)
    if channels is not None:
        if held:
            assert not probes, probes
        timelines = None
        if scheduler:
            assert held or schedules, 'missing dispatcher scheduler events'
            changes = schedule_events(schedules, set(completions))
            timelines = {tid: Timeline(changes[tid], 'unknown') for tid in completions}
        result['delivery'] = owner_delivery(sends, ends, connections, lengths, reads, writes, probes, completions,
                                            timelines)
    return result


def owner_delivery(sends, ends, connections, lengths, reads, writes, probes, completions, timelines):
    intervals = defaultdict(lambda: defaultdict(list))
    unmatched = Counter()
    open_release_overlaps = 0
    receives = {}
    for tid, done in completions.items():
        for stamp, key in done:
            if key[0] not in connections or key not in sends:
                continue
            sent, opcode, _ = sends[key]
            if opcode not in PROBES:
                continue
            assert ends[key] == (stamp, 0), key
            i = bisect_right(writes[tid], stamp)
            assert i, (opcode, key, 'no reply write')
            reply = writes[tid][i - 1]
            prior = writes[tid][i - 2] if i > 1 else 0
            assert [k for t, k in done if reply <= t <= stamp] == [key], (opcode, key)
            (received, size, entered), = [r for r in reads[tid] if max(prior + 1, sent) <= r[0] <= reply]
            assert size == lengths[key], (opcode, key, received, size)
            receives[key] = tid, received
            start, = stage.in_window(probes[tid, PROBES[opcode]], received, reply)
            stop, = stage.in_window(probes[tid, PROBES[opcode] + '_return'], start, reply)
            marks = [sent, received, start, stop, reply, stamp]
            labels = ('queue_and_receive', 'before_handler', 'handler', 'after_handler', 'reply_to_end')
            for label, lo, hi in zip(labels, marks[:-1], marks[1:], strict=True):
                assert lo <= hi, (opcode, key, marks)
                intervals[opcode][label].append(hi - lo)
            if timelines is not None:
                # Attribute to the dispatcher that received and replied to
                # this request, not the submitter or every daemon thread.
                for label, elapsed in receive_states(timelines[tid], sent, received, entered).items():
                    intervals[opcode][label].append(elapsed)
                unmatched[opcode] += entered is None
            intervals[opcode]['request'].append(stamp - sent)
    for opcode in PROBES:
        expected = sum(key[0] in connections and op == opcode for key, (_, op, _) in sends.items())
        assert len(intervals[opcode]['request']) == expected, (opcode, expected, intervals[opcode])
    if receives:
        release_work = defaultdict(list)
        for key, (tid, received) in receives.items():
            if sends[key][1] == 'FUSE_RELEASE':
                release_work[tid].append((received, ends[key][0]))
        for key, (tid, received) in receives.items():
            sent, opcode, _ = sends[key]
            if opcode != 'FUSE_OPEN':
                continue
            overlap = sum(max(0, min(received, end) - max(sent, start)) for start, end in release_work[tid])
            assert overlap <= received - sent, (key, overlap)
            intervals[opcode]['same_thread_release_overlap'].append(overlap)
            open_release_overlaps += overlap > 0
    result = {op: {key: summary(values) for key, values in phases.items() if values}
              for op, phases in intervals.items()}
    for op, count in unmatched.items():
        result[op]['unmatched_receive_count'] = count
    if receives:
        result['FUSE_OPEN']['same_thread_release_overlap_count'] = open_release_overlaps
    return result


def receive_states(timeline, sent, received, entered):
    # A receive can already be in progress when Linux sends the request or
    # when tracing starts. Never assign an unmatched receive to either side.
    states = timeline.split(sent, received)
    assert entered is None or entered <= received, (entered, received)
    boundary = max(sent, entered) if entered is not None else sent
    before = timeline.split(sent, boundary)
    result = {}
    for state, elapsed in states.items():
        result[f'dispatcher_{state}'] = elapsed
        result[f'before_receive_{state}'] = before[state]
        result[f'in_receive_{state}'] = elapsed - before[state] if entered is not None else 0
        result[f'unmatched_receive_{state}'] = elapsed if entered is None else 0
    return result


def file_offsets(cli):
    segments = []
    env = dict(os.environ, LC_ALL='C')
    for line in sp.check_output(['readelf', '-Wl', cli], text=True, env=env, timeout=30).splitlines():
        fields = line.split()
        if fields and fields[0] == 'LOAD' and 'E' in fields[6:-1]:
            offset, address, _, length = map(lambda x: int(x, 16), fields[1:5])
            segments.append((offset, address, length))
    offsets = {}
    for line in sp.check_output(['nm', '-n', cli], text=True, env=env, timeout=30).splitlines():
        fields = line.split()
        if len(fields) != 3 or fields[1] not in ('T', 't'):
            continue
        for method in PROBES.values():
            if not re.search(rf'14FuseVfsAdapter{len(method)}{method}17h[0-9a-f]{{16}}E$', fields[2]):
                continue
            address = int(fields[0], 16)
            location, = [offset + address - base for offset, base, size in segments
                         if base <= address < base + size]
            assert method not in offsets, method
            offsets[method] = location
    assert offsets.keys() == set(PROBES.values()), offsets
    return offsets


@contextmanager
def hook_owner(trace, pool, offsets, scheduler):
    events = trace / 'events'
    control = trace.parents[1] / 'uprobe_events'
    name = f'tfs_open_delivery_{os.getpid()}'
    assert not (events / name).exists() and re.fullmatch(r'[/a-zA-Z0-9._-]+', str(pool.cli)), pool.cli
    assert Path('/proc', str(pool.owner.pid), 'exe').resolve() == pool.cli, pool.owner.pid
    channels = stage.trace_filters(events, pool, os.getpid())
    (events / 'sched/sched_switch/enable').write_text('0\n')
    tasks = sorted(int(p.name) for p in (Path('/proc', str(pool.owner.pid), 'task')).iterdir())
    if scheduler:
        trace_tasks(trace, tasks)
        (trace / 'buffer_size_kb').write_text('512\n')
    condition = ' || '.join(f'common_pid == {tid}' for tid in tasks)
    if scheduler:
        # Match an entry for /dev/fuse only to the same thread's next read
        # return, including errors; another read cannot interleave on it.
        fuse_fd = ' || '.join(f'fd == {fd}' for fd in sorted(channels))
        enter = events / 'syscalls/sys_enter_read'
        (enter / 'filter').write_text(f'({condition}) && ({fuse_fd})\n')
        (enter / 'enable').write_text('1\n')
    with ExitStack() as cleanup:
        for method, offset in offsets.items():
            for kind, probe in [('p', method), ('r', method + '_return')]:
                target = f'{name}/{probe}'
                probe_command(control, f'{kind}:{target} {pool.cli}:{offset:#x}')
                cleanup.callback(probe_command, control, f'-:{target}')
                event = events / target
                (event / 'filter').write_text(condition + '\n')
                enable = event / 'enable'
                enable.write_text('1\n')
                cleanup.callback(enable.write_text, '0\n')
        yield channels


def probe_command(control, command):
    # Do not seek on tracefs or truncate other probe definitions.
    fd = os.open(control, os.O_WRONLY)
    try:
        line = (command + '\n').encode()
        assert os.write(fd, line) == len(line), command
    finally:
        os.close(fd)


def calls_for(paths, bodies, order, fds=(), defer_close=False):
    calls = []

    def timed(kind, operation, *args):
        start = monotonic_ns()
        result = operation(*args)
        calls.append((kind, start, monotonic_ns()))
        return result

    with ExitStack() as batch:
        for i in order:
            with ExitStack() as one:
                fd = fds[i] if fds else timed('open', os.open, paths[i], os.O_RDONLY)
                if not fds:
                    (batch if defer_close else one).callback(timed, 'close', os.close, fd)
                assert timed('pread', os.pread, fd, WIDTH, 0) == bodies[i], i
    return calls


def measure(pool, bodies, trial, offsets, scheduler, close_drain):
    paths = [pool.mnt / f'entry-{i}' for i in range(len(bodies))]
    order = list(range(len(paths)))
    random.Random(trial).shuffle(order)
    with tracer(False) as trace, (hook_owner(trace, pool, offsets, scheduler) if offsets else nullcontext()) as channels:
        # Include background request sends; match the mount connection using
        # the caller's synchronous requests instead of using process identity alone.
        (trace / 'events/fuse/fuse_request_send/filter').write_text('0\n')
        modes = ('immediate', 'deferred') if close_drain else ('immediate', 'held')
        for mode_index, mode in enumerate(modes if trial % 2 == 0 else modes[::-1]):
            held, defer_close = mode == 'held', mode == 'deferred'
            for traced in ((False, True) if mode_index == 0 else (True, False)):
                # Prime the exact pages and names for both measured arms.
                calls_for(paths, bodies, order)
                calls_for(paths, bodies, order)
                with ExitStack() as stack:
                    fds = [stack.enter_context(path.open('rb', buffering=0)).fileno()
                           for path in paths] if held else []
                    # Do not let setup closes contribute RELEASE events.
                    if traced:
                        sleep(.1)
                    initial = sample(pool)
                    with capture(trace) if traced else nullcontext():
                        before_steal, before_cpu = cpu_steal()['cpu']
                        calls = calls_for(paths, bodies, order, fds, defer_close)
                        after_steal, after_cpu = cpu_steal()['cpu']
                        if traced and not held:
                            # Collect completions outside the timed batch.
                            sleep(.1)
                    assert sample(pool) == initial, (trial, held, traced)
                row = dict(round=trial, held=held, traced=traced, reads=len(paths),
                           guest_steal_ticks=after_steal - before_steal, guest_cpu_ticks=after_cpu - before_cpu,
                           application={kind: summary(stop - start for k, start, stop in calls if k == kind)
                                        for kind in sorted(set(k for k, _, _ in calls))})
                if close_drain:
                    row['close_drain'] = mode
                if traced:
                    row.update(attribute((trace / 'trace').read_text(), calls, held, channels, scheduler, defer_close))
                print(json.dumps(row), flush=True)


def run(cli, scratch, rounds, delivery, scheduler, close_drain):
    scan.require_private_runtime()
    offsets = file_offsets(cli) if delivery else None
    scan.configure('one')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='fixed-reopen-stages-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            with tide_remount(pool, 'fixed-stages'):
                for trial in range(rounds):
                    measure(pool, bodies, trial, offsets, scheduler, close_drain)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                verify(mounted, bodies)
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=FILES)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', choices=(1, 6), default=6, type=int)
    parser.add_argument('--delivery', action='store_true', help='join FUSE receives and replies to owner handler probes')
    parser.add_argument('--scheduler', action='store_true', help='split pre-receive time by dispatcher state')
    parser.add_argument('--close-drain', action='store_true', help='compare immediate and batch-end closes')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    if args.scheduler and not args.delivery:
        parser.error('--scheduler requires --delivery')
    if args.close_drain and not args.scheduler:
        parser.error('--close-drain requires --scheduler')
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.delivery, args.scheduler,
        args.close_drain)
