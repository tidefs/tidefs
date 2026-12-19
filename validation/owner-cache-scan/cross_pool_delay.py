#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Locate warm FUSE read delay during a scan on a separate owner."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, nullcontext
import json
from multiprocessing import get_context
import os
from pathlib import Path
import random
from subprocess import check_output
import tempfile
from threading import Barrier
from time import perf_counter_ns, sleep

from cache_lifecycle import status
from cross_pool_watch import timings
from interleaved import BATCHES, HOT, WIDTH, Pool, advised, configure, contents, require_private_runtime, seed
from simultaneous import HOT_PASSES, check_status, checked_pread, overlap
from warm_read_delivery import attribute, stage
from warm_timing import capture, fuse_intervals, scheduled_reads, task_ids, trace_events, trace_tasks, tracer

ARMS = (('idle', False), ('tidefs', False), ('idle', True), ('tidefs', True))
CONTROL = (('idle', False), ('tidefs', False), ('tmpfs-paced', False), ('tmpfs-burst', False))
PROCESSES = (*CONTROL[:3], ('tidefs-process', False), ('tmpfs-paced-process', False))


def scan_reads(path, bodies, interval_ns, barrier):
    barrier.wait()
    reads = []
    start = perf_counter_ns()
    for i, body in enumerate(bodies):
        if interval_ns:
            remaining = start + i * interval_ns - perf_counter_ns()
            if remaining > 0:
                sleep(remaining / 10**9)
        with (path / f'cold-{i}').open('rb', buffering=0) as reader:
            reads.append(checked_pread(advised(reader), body))
    return reads


def scan_process(path, count, interval_ns, barrier, foreground_done, result):
    bodies = [contents('cold', i) for i in range(count)]
    reads = scan_reads(path, bodies, interval_ns, barrier)
    # Keep result serialization and IPC out of the foreground trial.
    if not foreground_done.wait(timeout=45):
        raise TimeoutError('warm reader did not finish')
    result.write_text(json.dumps(reads))


def close_process(peer):
    if peer.is_alive():
        peer.kill()
        peer.join(timeout=10)
    peer.close()


def measure(hot_pool, scan_pool, warm, cold, round_no, mode, traced, tmpfs, interval_ns):
    order = list(range(HOT))
    random.Random(420 + round_no).shuffle(order)
    process = mode.endswith('-process')
    scan_mode = mode.removesuffix('-process')
    scan_path = scan_pool.mnt if scan_mode == 'tidefs' else tmpfs
    pace = interval_ns if scan_mode == 'tmpfs-paced' else None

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
        if process:
            ctx = get_context('spawn')
            barrier = ctx.Barrier(2, timeout=10)
            foreground_done = ctx.Event()
            result = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=tmpfs.parent))) / 'reads.json'
            peer = ctx.Process(target=scan_process, args=(scan_path, len(cold), pace, barrier, foreground_done, result))
            peer.start()
            stack.callback(close_process, peer)
        else:
            barrier = Barrier(1 if mode == 'idle' else 2, timeout=10)
            tasks = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        with capture(trace) if traced else nullcontext():
            if not process:
                peer = tasks.submit(scan_reads, scan_path, cold, pace, barrier) if mode != 'idle' else None
            barrier.wait()
            foreground = [checked_pread(readers[i], warm[i]) for _ in range(HOT_PASSES) for i in order]
            if process:
                foreground_done.set()
                peer.join(timeout=45)
                assert peer.exitcode == 0, (mode, peer.exitcode)
                background = [tuple(read) for read in json.loads(result.read_text())]
            else:
                background = peer.result() if peer else []
        assert len(background) == (0 if mode == 'idle' else len(cold)), (mode, len(background))
        both = overlap(foreground, background)
        if background:
            assert both and len(overlap(background, foreground)) >= HOT, (mode, len(both))
            if scan_mode == 'tidefs':
                assert len(both) >= HOT
        hot, scanner = map(lambda pool: check_status(status(pool)), (hot_pool, scan_pool))
        assert (hot['hits'] - ready['hits'], hot['hit_bytes'] - ready['hit_bytes']) == (
            len(foreground), len(foreground) * WIDTH), (hot, ready)
        for key in ('retained_bytes', 'whole_files', 'windows', 'fills', 'evictions', 'sibling_grants'):
            assert hot[key] == ready[key], (key, ready, hot)
        if scan_mode == 'tidefs':
            assert (scanner['fills'], scanner['evictions']) == (len(cold), len(cold) - HOT), scanner
        else:
            assert scanner == empty, scanner
        row = dict(round=round_no, mode=mode, scanning=bool(background), traced=traced, warm_reads=len(foreground),
                   scan_reads=len(background), overlap_reads=len(both), warm_charge=hot['retained_bytes'],
                   warm=timings(foreground), overlap=timings(both), scan=timings(background))
        if background:
            span = background[0][0], background[-1][1]
            row['scan_span_ns'] = span[1] - span[0]
            window = overlap(foreground, [span])
            row['scan_window_reads'] = len(window)
            row['scan_window'] = timings(window)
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


def run(cli, scratch, rounds, reverse, tmpfs_rate, compare_processes):
    require_private_runtime()
    if tmpfs_rate:
        assert check_output(['findmnt', '-n', '-o', 'FSTYPE', '-T', scratch], text=True).strip() == 'tmpfs'
    configure('two')
    warm = [contents('hot', i) for i in range(HOT)]
    cold = [contents('cold', i) for i in range(HOT * BATCHES)]
    with tempfile.TemporaryDirectory(prefix='cross-pool-delay-', dir=scratch) as root, ExitStack() as stack:
        hot_pool, scan_pool = (Pool(cli, Path(root) / name, b's') for name in ('hot', 'scan'))
        for pool in (hot_pool, scan_pool):
            stack.callback(pool.close)
        seed(hot_pool, warm, [])
        seed(scan_pool, [], cold)
        tmpfs = None
        interval_ns = None
        if tmpfs_rate:
            tmpfs = Path(root) / 'tmpfs-control'
            tmpfs.mkdir()
            for i, body in enumerate(cold):
                (tmpfs / f'cold-{i}').write_bytes(body)
            interval_ns = WIDTH * 10**9 // (tmpfs_rate * (1 << 20))
        arms = PROCESSES if compare_processes else CONTROL if tmpfs_rate else ARMS
        if reverse:
            arms = arms[::-1]
        for round_no in range(rounds):
            rotate = round_no % len(arms)
            for mode, traced in arms[rotate:] + arms[:rotate]:
                tag = f'{round_no}-{mode}-{int(traced)}'
                for pool in (hot_pool, scan_pool):
                    pool.mount(tag, '--options', 'noatime')
                assert hot_pool.owner.pid != scan_pool.owner.pid
                try:
                    measure(hot_pool, scan_pool, warm, cold, round_no, mode, traced, tmpfs, interval_ns)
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
    parser.add_argument('--rounds', type=int, choices=range(1, 6))
    parser.add_argument('--reverse', action='store_true')
    parser.add_argument('--tmpfs-rate', type=int, metavar='MIB_PER_SEC',
                        help='compare idle, TideFS scan, paced tmpfs scan, and burst tmpfs scan without tracing')
    parser.add_argument('--compare-processes', action='store_true',
                        help='compare threaded and separate-process scanners instead of the burst arm')
    args = parser.parse_args()
    if args.tmpfs_rate is not None and not 1 <= args.tmpfs_rate <= 4096:
        parser.error('--tmpfs-rate must be between 1 and 4096')
    if args.compare_processes and args.tmpfs_rate is None:
        parser.error('--compare-processes requires --tmpfs-rate')
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    rounds = args.rounds or (5 if args.compare_processes else 4)
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), rounds,
        args.reverse, args.tmpfs_rate, args.compare_processes)
