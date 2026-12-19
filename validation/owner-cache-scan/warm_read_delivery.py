#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split confirmed warm FUSE read hits at daemon receive and reply."""

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
from contextlib import ExitStack, nullcontext
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import tempfile

from concurrent_warm import cpu_steal, seed, tide_mount
from warm_timing import (STATES, Timeline, capture, read_pass, sample, scan, schedule_events,
                         summary, tracer, WIDTH)

spec = importlib.util.spec_from_file_location('warm_xattr_stages', Path(__file__).resolve().parents[1]
                                               / 'local-read-progress' / 'warm-xattr-stages.py')
stage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stage)


def slow_read_stages(rows):
    # Rank by the reader's elapsed time, not by each stage separately.
    count = (len(rows) + 19) // 20
    slow = sorted(rows, key=lambda row: row[0], reverse=True)[:count]
    totals = Counter()
    largest = Counter()
    for _, stages in slow:
        totals.update(stages)
        longest = max(stages.values())
        names = [name for name, value in stages.items() if value == longest]
        largest[names[0] if len(names) == 1 else 'tie'] += 1
    return dict(reads=count, application_sum_ns=sum(elapsed for elapsed, _ in slow),
                stage_sum_ns=dict(totals), largest_stage=dict(largest))


def attribute(raw, calls, caller, channel_fds, kernel_warm, *, subset=None, competitor=None,
              tail=False, width=WIDTH):
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    events = stage.EVENT.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(events), raw[:1024]
    sends, ends = defaultdict(list), {}
    schedules = []
    callers = {caller} if competitor is None else {caller, competitor[0]}
    reads, writes, completions = defaultdict(list), defaultdict(list), defaultdict(list)
    for tid, sec, frac, name, extra in events:
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        if name in ('fuse_request_send', 'fuse_request_end'):
            request = stage.REQUEST.fullmatch(extra.strip())
            assert request, extra
            key = request[1], request[2]
            if name == 'fuse_request_send':
                sent = re.fullmatch(r'opcode 15 \(FUSE_READ\) len (\d+)', request[3])
                assert int(tid) in callers and sent, extra
                sends[int(tid)].append((stamp, key, int(sent[1])))
            else:
                assert key not in ends, key
                ends[key] = stamp, tid, request[3]
                completions[tid].append(stamp)
        elif name in ('sys_exit_read', 'sys_read'):
            result = stage.RESULT.search(extra)
            assert result, extra
            reads[tid].append((stamp, int(result[1], 16)))
        elif name in ('sys_enter_writev', 'sys_writev'):
            fd = stage.FD.search(extra)
            assert fd and int(fd[1], 0) in channel_fds, extra
            writes[tid].append(stamp)
        elif name in ('sched_switch', 'sched_wakeup'):
            if competitor is not None:
                schedules.append((int(tid), stamp, name, extra))
        else:
            raise AssertionError(name)
    if kernel_warm:
        assert not sends, sends
        return dict(requests=0)

    def join(calls, sender):
        requests = sends[sender]
        keys = {key for _, key, _ in requests}
        assert len(requests) == len(keys) == len(calls)
        assert len({key[0] for key in keys}) <= 1
        for (sent, key, length), (start, stop) in zip(requests, calls, strict=True):
            end, tid, result = ends[key]
            assert result == f'len {width + 16} error 0', result
            # A cold request can be dispatched after the warm send. Anchor
            # the inline warm reply to its exact completion, then match the
            # receive since the previous FUSE write on that same dispatcher.
            limit = bisect_right(writes[tid], end)
            assert limit, (key, tid, 'missing reply write')
            reply = writes[tid][limit - 1]
            assert stage.in_window(completions[tid], reply, end) == [end], (key, tid, 'ambiguous reply write')
            prior_reply = writes[tid][limit - 2] if limit > 1 else 0
            first = bisect_right(reads[tid], (max(prior_reply, sent - 1), 2**64))
            last = bisect_right(reads[tid], (end, 2**64))
            # A reply on a different worker or a deferred reply must not be
            # attributed as if it were the receiver's current request.
            assert last == first + 1 and reads[tid][first][1] == length, (key, tid, reads[tid][first:last])
            received = reads[tid][first][0]
            assert start - 999 <= sent <= received <= reply <= end <= stop + 999, (key, start, sent, received, reply, end, stop)
            yield int(tid), start, stop, sent, received, reply, end

    foreground = list(join(calls, caller))
    if competitor is not None:
        assert subset is not None
        scanner, cold_calls = competitor
        cold = list(join(cold_calls, scanner))
        assert len({key[0] for group in sends.values() for _, key, _ in group}) == 1
        wait = dispatch_wait(foreground, cold, schedules, subset)
    samples = defaultdict(list)
    selected = defaultdict(list)
    tail_rows = []
    for _, start, stop, sent, received, reply, end in foreground:
        intervals = dict(before_send=max(0, sent - start), send_to_daemon=received - sent,
                         daemon_receive_to_reply=reply - received, reply_to_completion=end - reply,
                         completion_to_return=max(0, stop - end))
        if tail:
            tail_rows.append((stop - start, intervals))
        for name, elapsed in intervals.items():
            samples[name].append(elapsed)
            if subset is not None and (start, stop) in subset:
                selected[name].append(elapsed)
    result = dict(requests=len(foreground), stages={name: summary(values) for name, values in samples.items()})
    if tail:
        result['slowest_five_percent'] = slow_read_stages(tail_rows)
    if subset is not None:
        assert all(len(values) == len(subset) for values in selected.values()) and (selected or not subset)
        result['overlap_stages'] = {name: summary(values) for name, values in selected.items()}
    if competitor is not None:
        result['receive_wait'] = wait
    return result


def dispatch_wait(foreground, cold, events, subset):
    """Partition wait on the eventual receiver, not every owner thread."""
    tids = {row[0] for row in foreground + cold}
    assert len(tids) == 1, tids
    tid, = tids
    timeline = Timeline(schedule_events(events, tids)[tid], 'unknown')
    assert timeline.times, 'no scheduler observations on the receiver'
    begins = [row[4] for row in cold]
    ends = [row[6] for row in cold]
    assert all(end <= begin for end, begin in zip(ends, begins[1:]))
    totals = {label: dict.fromkeys(STATES, 0) for label in ('cold_dispatch', 'outside_cold_dispatch')}
    waits = 0
    intersected = 0
    for _, start, stop, sent, received, _, _ in foreground:
        if (start, stop) not in subset:
            continue
        waits += 1
        whole = timeline.split(sent, received)
        inside = dict.fromkeys(STATES, 0)
        i = bisect_right(ends, sent)
        touched = i < len(begins) and begins[i] < received
        while i < len(begins) and begins[i] < received:
            for state, ns in timeline.split(max(sent, begins[i]), min(received, ends[i])).items():
                inside[state] += ns
            i += 1
        intersected += touched
        for state in STATES:
            assert inside[state] <= whole[state]
            totals['cold_dispatch'][state] += inside[state]
            totals['outside_cold_dispatch'][state] += whole[state] - inside[state]
    assert waits == len(subset)
    return dict(samples=waits, cold_dispatch_overlap=intersected, states=totals)


def measure(pool, bodies, round_index, compare_widths):
    with tide_mount(pool, f'measure-{round_index}') as root, ExitStack() as stack:
        fds = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0)).fileno()
               for i in range(len(bodies))]
        for fd in fds:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        order = list(range(len(bodies)))
        random.Random(round_index).shuffle(order)
        read_pass(fds, bodies, order)
        read_pass(fds, bodies, order)
        widths = [4096, WIDTH] if compare_widths else [WIDTH]
        if round_index // 2 % 2:
            widths.reverse()
        expected = {width: [body[:width] for body in bodies] for width in widths}
        with tracer(False) as trace:
            events = trace / 'events'
            caller = os.getpid()
            channels = stage.trace_filters(events, pool, caller)
            (events / 'sched/sched_switch/enable').write_text('0\n')
            (events / 'fuse/fuse_request_send/filter').write_text(f'common_pid == {caller} && opcode == 15\n')
            (trace / 'buffer_size_kb').write_text('512\n')
            tracing = (False, True) if round_index % 2 == 0 else (True, False)
            for traced in tracing:
                for width, kernel_warm in ((w, warm) for w in widths for warm in (False, True)):
                    before, charge = sample(pool)
                    stolen, ticks = cpu_steal()['cpu']
                    with capture(trace) if traced else nullcontext():
                        calls = read_pass(fds, expected[width], order, drop_pages=not kernel_warm, width=width)
                    stolen_after, ticks_after = cpu_steal()['cpu']
                    raw = (trace / 'trace').read_text() if traced else None
                    after, final_charge = sample(pool)
                    delta = {key: after[key] - before[key] for key in before}
                    expected_hits = 0 if kernel_warm else len(calls)
                    assert delta['hits'] == expected_hits and delta['hit_bytes'] == expected_hits * width, delta
                    assert not any(delta[k] for k in ('misses', 'fills', 'evictions')), delta
                    assert final_charge == charge > 0, (final_charge, charge)
                    row = dict(round=round_index, traced=traced, kernel_warm=kernel_warm,
                               reads=len(calls), application=summary(end - start for start, end in calls),
                               owner_probe_sum_ns=delta['hit_probe_ns'],
                               guest_steal_ticks=stolen_after - stolen, guest_cpu_ticks=ticks_after - ticks)
                    if compare_widths:
                        row['read_bytes'] = width
                    if traced:
                        row.update(attribute(raw, calls, caller, channels, kernel_warm,
                                             tail=not kernel_warm, width=width))
                    print(json.dumps(row), flush=True)


def run(cli, scratch, rounds, files, compare_widths):
    scan.require_private_runtime()
    scan.configure('one')
    bodies = [scan.data(i) for i in range(files)]
    with tempfile.TemporaryDirectory(prefix='warm-read-delivery-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            for seq in range(rounds):
                measure(pool, bodies, seq, compare_widths)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                for i, body in enumerate(bodies):
                    assert (mounted / f'entry-{i}').read_bytes() == body
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=len(bodies))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', choices=range(1, 9), type=int, default=6)
    parser.add_argument('--files', choices=(32, 112), type=int, default=32)
    parser.add_argument('--compare-widths', action='store_true',
                        help='pair 4 KiB and 128 KiB reads from warmed 128 KiB files')
    args = parser.parse_args()
    assert __debug__ and os.uname().machine == 'x86_64' and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.files, args.compare_widths)
