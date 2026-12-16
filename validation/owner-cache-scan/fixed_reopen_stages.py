#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute warm fixed-mount reopens to app calls and FUSE requests."""

import argparse
from bisect import bisect_right
from collections import Counter, defaultdict
from contextlib import ExitStack, nullcontext
import json
import os
from pathlib import Path
import random
import re
import tempfile
from time import monotonic_ns, sleep

from concurrent_warm import cpu_steal, seed, tide_mount
from fixed_remount_timing import sample, tide_remount, verify
from warm_read_delivery import stage
from warm_timing import capture, scan, summary, tracer, WIDTH

FILES = 32
SEND = re.compile(r'^opcode \d+ \((FUSE_\w+)\) len \d+$')
END = re.compile(r'^len \d+ error (-?\d+)$')


def attribute(raw, calls, held):
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    events = stage.EVENT.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(events), raw[:1024]
    sends, ends = {}, {}
    for tid, sec, frac, name, extra in events:
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        conn, unique, details = stage.REQUEST.fullmatch(extra.strip()).groups()
        key = conn, unique
        if name == 'fuse_request_send':
            assert key not in sends, key
            sends[key] = stamp, SEND.fullmatch(details)[1], int(tid)
        else:
            assert name == 'fuse_request_end' and key not in ends, (name, key)
            ends[key] = stamp, int(END.fullmatch(details)[1])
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
    assert matched['open:FUSE_OPEN'] == len(closes), matched
    assert len(releases) == len(closes), (len(releases), len(closes), operations)
    after_close = 0
    for (sent, key), (start, stop) in zip(sorted(releases), closes, strict=True):
        assert start - 999 <= sent <= stop + 999, (sent, start, stop, key)
        if key in ends:
            end, error = ends[key]
            assert not error, key
            after_close += end > stop + 999
    completed = sum(key in ends for _, key in releases)
    return dict(opcodes=dict(operations), matched=dict(matched), synchronous_ns=synchronous_ns,
                request_ns={op: summary(values) for op, values in receive.items()},
                release_complete=completed, release_after_close=after_close)


def calls_for(paths, bodies, order, fds=()):
    calls = []

    def timed(kind, operation, *args):
        start = monotonic_ns()
        result = operation(*args)
        calls.append((kind, start, monotonic_ns()))
        return result

    for i in order:
        fd = fds[i] if fds else timed('open', os.open, paths[i], os.O_RDONLY)
        try:
            assert timed('pread', os.pread, fd, WIDTH, 0) == bodies[i], i
        finally:
            if not fds:
                timed('close', os.close, fd)
    return calls


def measure(pool, bodies, trial):
    paths = [pool.mnt / f'entry-{i}' for i in range(len(bodies))]
    order = list(range(len(paths)))
    random.Random(trial).shuffle(order)
    with tracer(False) as trace:
        # Include background request sends; match the mount connection using
        # the caller's synchronous requests instead of using process identity alone.
        (trace / 'events/fuse/fuse_request_send/filter').write_text('0\n')
        for held in ((False, True) if trial % 2 == 0 else (True, False)):
            for traced in ((False, True) if (trial + held) % 2 == 0 else (True, False)):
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
                        calls = calls_for(paths, bodies, order, fds)
                        after_steal, after_cpu = cpu_steal()['cpu']
                        if traced and not held:
                            # Collect completions outside the timed batch.
                            sleep(.1)
                    assert sample(pool) == initial, (trial, held, traced)
                row = dict(round=trial, held=held, traced=traced, reads=len(paths),
                           guest_steal_ticks=after_steal - before_steal, guest_cpu_ticks=after_cpu - before_cpu,
                           application={kind: summary(stop - start for k, start, stop in calls if k == kind)
                                        for kind in sorted(set(k for k, _, _ in calls))})
                if traced:
                    row.update(attribute((trace / 'trace').read_text(), calls, held))
                print(json.dumps(row), flush=True)


def run(cli, scratch, rounds):
    scan.require_private_runtime()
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
                    measure(pool, bodies, trial)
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
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
