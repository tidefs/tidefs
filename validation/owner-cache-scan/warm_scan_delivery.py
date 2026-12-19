#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split foreground FUSE cache-hit delivery with and without a concurrent scan."""

import argparse
from concurrent.futures import Future, ThreadPoolExecutor
from contextlib import ExitStack, contextmanager, nullcontext
import json
import os
from pathlib import Path
import random
import tempfile
from threading import Event, get_native_id

from concurrent_warm import cpu_steal, seed, tide_mount
from rotated import HOT_PASSES, PACED_SCAN_HZ, PACED_WARM_HZ, paced_pair, schedule_stats
from simultaneous import check_status, overlap
from warm_read_delivery import attribute, stage
from warm_timing import (capture, read_pass, scan, summary, task_ids, trace_tasks, tracer,
                         HOT, MAX_SCAN, WIDTH)

MODES = ('idle', 'scan')
PHASE_MODES = (*MODES, 'shifted')
SCAN_DELAY_NS = 1_000_000


def stats(pool):
    status = json.loads(pool.ctl('pool', 'status', pool.name, '--cache-only', '--json'))
    row = check_status(status)
    assert row is not None, status
    cache = status['mounted_read_cache']
    return row | {name: value for name, value in cache['activity'].items()
                  if name == 'hit_probe_ns' or name.startswith('fixed_reads_')}


@contextmanager
def stage_arm(pool, path):
    if path is not None:
        assert not path.exists()
        pool.env['TIDEFS_QA_SCAN_STAGES'] = str(path)
    try:
        yield
    finally:
        if path is not None:
            del pool.env['TIDEFS_QA_SCAN_STAGES']


def measure(pool, bodies, trial, mode, traced, scratch, dispatch, options, stage_dir, scan_phase,
            fixed_workers=None):
    paced = scan_phase or fixed_workers is not None
    stage_path = stage_dir / f'{trial}.stages' if stage_dir and mode == 'scan' else None
    tag = f'{trial}-{mode}-{traced}-{fixed_workers}'
    with stage_arm(pool, stage_path), tide_mount(pool, tag, *options) as root, ExitStack() as stack:
        if fixed_workers is not None:
            assert os.statvfs(root).f_flag & os.ST_RDONLY
        readers = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0))
                   for i in range(len(bodies) if mode != 'idle' else HOT)]
        fds = [reader.fileno() for reader in readers]
        if stage_path is not None:
            inodes = [os.fstat(fd).st_ino for fd in fds[HOT:]]
            assert len(set(inodes)) == MAX_SCAN
            stage_path.with_suffix('.inodes').write_text('\n'.join(map(str, inodes)) + '\n')
        for fd in fds:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        hot = random.Random(420 + trial).sample(range(HOT), HOT)
        assert stats(pool)['retained_bytes'] == 0
        read_pass(fds, bodies, hot * 3)
        before = stats(pool)
        assert (before['whole_files'], before['windows'], before['two_chance_bytes']) == (HOT, 0, HOT * WIDTH)
        assert before['retained_bytes'] <= 16 << 20 < before['retained_bytes'] + WIDTH
        scanner = None
        if mode == 'scan' and not paced:
            tasks = stack.enter_context(ThreadPoolExecutor(max_workers=1))
            started = Future()
            go = Event()

            def scan_once():
                started.set_result(get_native_id())
                if not go.wait(timeout=30):
                    raise TimeoutError('scan start')
                return read_pass(fds, bodies, range(HOT, HOT + MAX_SCAN))

            peer = tasks.submit(scan_once)
            scanner = started.result(timeout=30)
        caller = get_native_id()
        trace = stack.enter_context(tracer(False)) if traced else None
        if trace is not None:
            events = trace / 'events'
            channels = stage.trace_filters(events, pool, caller)
            if dispatch and scanner is not None:
                callers = f'(common_pid == {caller} || common_pid == {scanner})'
                trace_tasks(trace, task_ids(pool.status()['pid']))
                (trace / 'buffer_size_kb').write_text('4096\n')
            else:
                callers = f'common_pid == {caller}'
                (events / 'sched/sched_switch/enable').write_text('0\n')
                (trace / 'buffer_size_kb').write_text('2048\n')
            (events / 'fuse/fuse_request_send/filter').write_text(f'{callers} && opcode == 15\n')
        stolen, ticks = cpu_steal()['cpu']
        with capture(trace) if traced else nullcontext():
            if paced:
                phase = SCAN_DELAY_NS if mode == 'shifted' else 0
                count = 0 if mode == 'idle' else MAX_SCAN
                origin, warm, cold, scan_pid = paced_pair(readers, bodies, hot * HOT_PASSES,
                                                         count, scan_delay_ns=phase)
                assert (len(warm), len(cold)) == (HOT * HOT_PASSES, count)
            else:
                if scanner is not None:
                    go.set()
                warm = read_pass(fds, bodies, hot * HOT_PASSES)
                cold = peer.result() if scanner is not None else []
        later_steal, later_ticks = cpu_steal()['cpu']
        after = stats(pool)
        delta = {key: after[key] - before[key] for key in before}
        assert (delta['hits'], delta['hit_bytes']) == (len(warm), len(warm) * WIDTH), delta
        assert delta['misses'] == delta['scan_bypasses'] == len(cold), delta
        assert not any(delta[k] for k in ('retained_bytes', 'fills', 'evictions', 'sibling_grants')), delta
        both = overlap(warm, cold)
        assert paced or not cold or min(len(both), len(overlap(cold, warm))) >= HOT, (trial, len(both))
        row = dict(trial=trial, mode=mode, traced=traced, reads=len(warm), scan_reads=len(cold),
                   application=summary(stop - start for start, stop in warm),
                   overlap_application=summary(stop - start for start, stop in both) if both else None,
                   overlapping=len(both),
                   scan_span_ns=cold[-1][1] - cold[0][0] if cold else None,
                   charge=after['retained_bytes'], counters=delta, guest_steal_ticks=later_steal - stolen,
                   guest_cpu_ticks=later_ticks - ticks)
        if paced:
            row.update(scan_delay_ns=phase, scanner_pid=scan_pid,
                       warm_schedule=schedule_stats(warm, origin, PACED_WARM_HZ),
                       scan_schedule=schedule_stats(cold, origin + phase, PACED_SCAN_HZ) if cold else None)
        if fixed_workers is not None:
            assert delta['fixed_reads_deferred'] == (len(cold) if fixed_workers else 0), delta
            row.update(worker_credit=fixed_workers, scan_application=summary(stop - start for start, stop in cold)
                       if cold else None)
        if traced:
            raw = (trace / 'trace').read_text()
            try:
                competitor = (scanner, cold) if dispatch and scanner is not None else None
                row.update(attribute(raw, warm, caller, channels, False, subset=set(both),
                                     competitor=competitor, tail=scan_phase))
            except AssertionError:
                (scratch / f'failed-{trial}-{mode}.trace').write_text(raw)
                (scratch / f'failed-{trial}-{mode}.json').write_text(json.dumps(dict(warm=warm, cold=cold)))
                raise
        if stage_path is not None:
            row['scan_application'] = summary(stop - start for start, stop in cold)
        print(json.dumps(row), flush=True)
    if stage_path is not None:
        assert stage_path.is_file(), stage_path


def run(cli, scratch, rounds, reverse, dispatch, worker_comparison, stage_dir, scan_phase, paced_fixed_worker):
    scan.require_private_runtime()
    scan.configure('one')
    options = ()
    if worker_comparison or paced_fixed_worker:
        workers = Path('/run/tidefs/worker-slots')
        workers.mkdir(mode=0o755)
        (workers / 'limit').write_text('3\n')
        for i in range(3):
            (workers / f'slot-{i}').touch(exist_ok=False)
        options = ('--active-worker-limit', '3')
    bodies = [scan.data(i) for i in range(HOT + MAX_SCAN)]
    with tempfile.TemporaryDirectory(prefix='warm-scan-delivery-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            for trial in range(rounds):
                modes = PHASE_MODES if scan_phase else MODES
                order = modes[::-1] if bool(trial % 2) != reverse else modes
                for mode in order:
                    if paced_fixed_worker:
                        for credit in ((3, 0) if bool((trial + modes.index(mode)) % 2) != reverse else (0, 3)):
                            args = ('--read-only',) + (options if credit else ())
                            measure(pool, bodies, trial, mode, False, scratch, False, args, None, False, credit)
                        continue
                    flags = (True, False) if bool((trial + modes.index(mode)) % 2) != reverse else (False, True)
                    for traced in ((False,) if worker_comparison else flags):
                        measure(pool, bodies, trial, mode, traced, scratch, dispatch, options, stage_dir, scan_phase)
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
    parser.add_argument('--rounds', choices=range(1, 7), type=int, default=4)
    parser.add_argument('--reverse', action='store_true')
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--dispatch', action='store_true', help='join competing inline dispatch and scheduler state')
    modes.add_argument('--worker-comparison', action='store_true', help='use identical worker credit without inline-only tracing')
    modes.add_argument('--scan-phase', action='store_true', help='pace separate readers with and without a scan delay')
    modes.add_argument('--paced-fixed-worker', action='store_true', help='compare read-only imports with and without worker credit')
    parser.add_argument('--stage-dir', type=Path, help='existing empty QA timing directory')
    args = parser.parse_args()
    if args.stage_dir is not None:
        assert args.worker_comparison
        args.stage_dir = args.stage_dir.resolve(strict=True)
        assert args.stage_dir.is_dir() and not any(args.stage_dir.iterdir())
    assert __debug__ and os.uname().machine == 'x86_64' and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reverse,
        args.dispatch, args.worker_comparison, args.stage_dir, args.scan_phase, args.paced_fixed_worker)
