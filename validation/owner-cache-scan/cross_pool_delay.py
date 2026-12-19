#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Locate warm FUSE read delay during a scan on a separate owner."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, nullcontext
import json
import os
from pathlib import Path
import random
import tempfile
from threading import Barrier

from cache_lifecycle import status
from cross_pool_watch import timings
from interleaved import BATCHES, HOT, WIDTH, Pool, advised, configure, contents, require_private_runtime, seed
from simultaneous import HOT_PASSES, check_status, checked_pread, overlap
from warm_read_delivery import attribute, stage
from warm_timing import capture, fuse_intervals, scheduled_reads, task_ids, trace_events, trace_tasks, tracer

ARMS = ((False, False), (True, False), (False, True), (True, True))


def measure(hot_pool, scan_pool, warm, cold, round_no, scanning, traced):
    order = list(range(HOT))
    random.Random(420 + round_no).shuffle(order)
    barrier = Barrier(2 if scanning else 1, timeout=10)

    def scan():
        barrier.wait()
        reads = []
        for i, body in enumerate(cold):
            with (scan_pool.mnt / f'cold-{i}').open('rb', buffering=0) as reader:
                reads.append(checked_pread(advised(reader), body))
        return reads

    with ExitStack() as stack:
        readers = [advised(stack.enter_context((hot_pool.mnt / f'hot-{i}').open('rb', buffering=0)))
                   for i in range(HOT)]
        for _ in range(3):
            for i in order:
                checked_pread(readers[i], warm[i])
        ready = check_status(status(hot_pool))
        empty = check_status(status(scan_pool))
        assert ready['whole_files'] == HOT and ready['two_chance_bytes'] == HOT * WIDTH, ready
        assert ready['retained_bytes'] <= 16 << 20 < ready['retained_bytes'] + WIDTH, ready
        assert not any(empty.values()), empty
        trace = stack.enter_context(tracer(True)) if traced else None
        caller = os.getpid()
        if trace is not None:
            daemon = task_ids(hot_pool.owner.pid)
            fds = stage.trace_filters(trace / 'events', hot_pool, caller)
            (trace / 'events/fuse/fuse_request_send/filter').write_text(f'common_pid == {caller} && opcode == 15\n')
            (trace / 'buffer_size_kb').write_text('8192\n')
            trace_tasks(trace, daemon | {caller})
        tasks = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        with capture(trace) if traced else nullcontext():
            peer = tasks.submit(scan) if scanning else None
            barrier.wait()
            foreground = [checked_pread(readers[i], warm[i]) for _ in range(HOT_PASSES) for i in order]
            background = peer.result() if peer else []
        both = overlap(foreground, background)
        assert not scanning or min(len(both), len(overlap(background, foreground))) >= HOT
        hot, scanner = map(lambda pool: check_status(status(pool)), (hot_pool, scan_pool))
        assert (hot['hits'] - ready['hits'], hot['hit_bytes'] - ready['hit_bytes']) == (
            len(foreground), len(foreground) * WIDTH), (hot, ready)
        for key in ('retained_bytes', 'whole_files', 'windows', 'fills', 'evictions', 'sibling_grants'):
            assert hot[key] == ready[key], (key, ready, hot)
        if scanning:
            assert (scanner['fills'], scanner['evictions']) == (len(cold), len(cold) - HOT), scanner
        else:
            assert scanner == empty, scanner
        row = dict(round=round_no, scanning=scanning, traced=traced, warm_reads=len(foreground),
                   scan_reads=len(background), overlap_reads=len(both), warm_charge=hot['retained_bytes'],
                   warm=timings(foreground), overlap=timings(both), scan=timings(background))
        if trace is not None:
            raw = (trace / 'trace').read_text()
            row.update(attribute(raw, foreground, caller, fds, False, subset=set(both) or None, tail=True))
            events = trace_events(raw)
            pairs = fuse_intervals(raw, foreground, events)
            row['scheduler'] = scheduled_reads(events, foreground, pairs, caller, daemon)
            if both:
                chosen = set(both)
                row['overlap_scheduler'] = scheduled_reads(
                    events, both, [p for r, p in zip(foreground, pairs, strict=True) if r in chosen], caller, daemon)
        print(json.dumps(row), flush=True)


def run(cli, scratch, rounds, reverse):
    require_private_runtime()
    configure('two')
    warm = [contents('hot', i) for i in range(HOT)]
    cold = [contents('cold', i) for i in range(HOT * BATCHES)]
    with tempfile.TemporaryDirectory(prefix='cross-pool-delay-', dir=scratch) as root, ExitStack() as stack:
        hot_pool, scan_pool = (Pool(cli, Path(root) / name, b's') for name in ('hot', 'scan'))
        for pool in (hot_pool, scan_pool):
            stack.callback(pool.close)
        seed(hot_pool, warm, [])
        seed(scan_pool, [], cold)
        arms = ARMS[::-1] if reverse else ARMS
        for round_no in range(rounds):
            rotate = round_no % len(arms)
            for scanning, traced in arms[rotate:] + arms[:rotate]:
                tag = f'{round_no}-{int(scanning)}-{int(traced)}'
                for pool in (hot_pool, scan_pool):
                    pool.mount(tag, '--options', 'noatime')
                assert hot_pool.owner.pid != scan_pool.owner.pid
                try:
                    measure(hot_pool, scan_pool, warm, cold, round_no, scanning, traced)
                finally:
                    scan_pool.export()
                    hot_pool.export()
        verified = 0
        for pool, kind, bodies in ((hot_pool, 'hot', warm), (scan_pool, 'cold', cold)):
            pool.mount('verify', '--read-only')
            try:
                for i, body in enumerate(bodies):
                    assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
                    verified += 1
            finally:
                pool.export()
        print(json.dumps(dict(verified_files=verified)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 5), default=4)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reverse)
