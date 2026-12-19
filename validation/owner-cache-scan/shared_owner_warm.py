#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare simultaneous warm reads on one Pool owner and on two."""

import argparse
from contextlib import ExitStack
import json
import multiprocessing as mp
import os
from pathlib import Path
import random
import tempfile
from time import monotonic_ns

from concurrent_warm import cpu_steal, seed
from sibling_scan import COUNTERS, mounts, status
from simultaneous import overlap
from warm_timing import WIDTH, read_pass, scan, summary


FILES = 32
PASSES = 32
LAYOUTS = ('shared', 'separate')
WIDTHS = (4096, WIDTH)


def reader(fds, want, indices, width, gate, output):
    with output:
        gate.wait()
        intervals = []
        for i in indices:
            fd = fds[i]
            os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
            start = monotonic_ns()
            got = os.pread(fd, width, 0)
            end = monotonic_ns()
            assert got == want[i], (i, len(got))
            intervals.append((start, end))
        output.send(intervals)


def verify(before, after, assignment, width):
    for pool, ((baseline, old), (sample, current)) in enumerate(zip(before, after)):
        assert sample['import_id'] == baseline['import_id']
        assert sample['retained_bytes'] == baseline['retained_bytes']
        gains = dict.fromkeys(COUNTERS, 0)
        for carrier in (0, 1):
            a, b = old[carrier], current[carrier]
            assert a['dataset_id'] == b['dataset_id']
            assert a['retained_bytes'] == b['retained_bytes']
            assert a['mount_residency'] == b['mount_residency']
            assert a['mount_residency']['whole_files'] == FILES
            expected = dict.fromkeys(COUNTERS, 0)
            if (pool, carrier) in assignment:
                expected.update(hits=FILES * PASSES, hit_bytes=FILES * PASSES * width)
            changes = {key: b['mount_activity'][key] - a['mount_activity'][key] for key in COUNTERS}
            assert changes == expected, (pool, carrier, expected, changes)
            for key, value in changes.items():
                gains[key] += value
        assert gains == {k: sample['activity'][k] - baseline['activity'][k] for k in COUNTERS}


def measure(pools, fds, bodies, trial, layout, width, root_pool):
    ctx = mp.get_context('fork')
    gate = ctx.Barrier(3, timeout=15)
    assignment = ((root_pool, 0), (root_pool if layout == 'shared' else 1 - root_pool, 1))
    indices = random.Random(12700 + trial).sample(range(FILES), FILES) * PASSES
    tasks, outputs = [], []
    try:
        for pool, carrier in assignment:
            inbound, outbound = ctx.Pipe(duplex=False)
            want = [body[:width] for body in bodies[carrier]]
            task = ctx.Process(target=reader,
                               args=(fds[pool][carrier], want, indices, width, gate, outbound))
            with outbound:
                task.start()
            tasks.append(task)
            outputs.append(inbound)
        before = [status(pool) for pool in pools]
        steal0, ticks0 = cpu_steal()['cpu']
        gate.wait()
        samples = []
        for output in outputs:
            assert output.poll(45), 'reader timed out'
            samples.append(output.recv())
        steal1, ticks1 = cpu_steal()['cpu']
        for task in tasks:
            task.join(5)
            assert task.exitcode == 0, task.exitcode
        after = [status(pool) for pool in pools]
    finally:
        for output in outputs:
            output.close()
        for task in tasks:
            if task.is_alive():
                task.terminate()
                task.join(5)
            task.close()

    verify(before, after, assignment, width)
    intervals = samples[0] + samples[1]
    coincident = overlap(samples[0], samples[1]) + overlap(samples[1], samples[0])
    assert len(coincident) >= FILES, len(coincident)
    return dict(trial=trial, layout=layout, width=width, root_pool=root_pool,
                reads=len(intervals), overlapping=len(coincident),
                application=summary(t1 - t0 for t0, t1 in intervals),
                overlap_application=summary(t1 - t0 for t0, t1 in coincident),
                span_ns=max(t1 for _, t1 in intervals) - min(t0 for t0, _ in intervals),
                guest_steal_ticks=steal1 - steal0, guest_cpu_ticks=ticks1 - ticks0)


def main(cli, scratch, rounds, reverse):
    scan.require_private_runtime()
    scan.configure('two')
    bodies = [[scan.data(role * FILES + i) for i in range(FILES)] for role in (0, 1)]
    with tempfile.TemporaryDirectory(prefix='shared-owner-warm-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pools, children = [], []
        for i in range(2):
            pool = scan.Pool(cli, work / f'pool-{i}', b's')
            stack.callback(pool.close)
            child = work / f'child-{i}'
            child.mkdir()
            pools.append(pool)
            children.append(child)
            pool.seed()
            pool.mount('create-child')
            pool.ctl('dataset', 'create', 'filesystem', pool.name + '/child', '--no-mount')
            pool.export()
            with mounts(pool, child, 'seed-both') as paths:
                for path, want in zip(paths, bodies):
                    seed(path, want)

        with ExitStack() as wave:
            points = [wave.enter_context(mounts(pool, child, 'read'))
                      for pool, child in zip(pools, children)]
            fds = [[[wave.enter_context((path / f'entry-{i}').open('rb', buffering=0)).fileno()
                     for i in range(FILES)] for path in paths] for paths in points]
            for across_pool in fds:
                for files, want in zip(across_pool, bodies):
                    for fd in files:
                        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                    read_pass(files, want, list(range(FILES)) * 3)
            for trial in range(rounds):
                root_pool = (trial + reverse) % 2
                for width in WIDTHS[::-1] if bool(trial % 2) != reverse else WIDTHS:
                    order = LAYOUTS[::-1] if bool(trial // 2 % 2) != reverse else LAYOUTS
                    for layout in order:
                        result = measure(pools, fds, bodies, trial, layout, width, root_pool)
                        print(json.dumps(result), flush=True)

        for pool, child in zip(pools, children):
            with mounts(pool, child, 'verify', ro=True) as paths:
                for path, want in zip(paths, bodies):
                    for i, body in enumerate(want):
                        assert (path / f'entry-{i}').read_bytes() == body, (path, i)
    print(json.dumps(dict(verified_files=4 * FILES, pairs=2 * rounds)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reverse)
