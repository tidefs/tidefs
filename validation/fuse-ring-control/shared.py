#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a shared SQ/CQ with classic and stock per-CPU libfuse delivery."""

import argparse
from concurrent.futures import ProcessPoolExecutor
from functools import partial
import multiprocessing as mp
import os
from pathlib import Path
from time import monotonic_ns

from check import PAYLOAD, arm


def at_cpu(root, cpu, index, count, width, barrier=None):
    original = os.sched_getaffinity(0)
    os.sched_setaffinity(0, {cpu})
    try:
        with (root / 'payload').open('rb', buffering=0) as f:
            fd = f.fileno()
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            if barrier is not None:
                barrier.wait(timeout=8)
            first = monotonic_ns()
            elapsed = []
            for i in range(count):
                offset = (index * 2 + i % 2) * width if width == 4096 else 0
                os.posix_fadvise(fd, offset, width, os.POSIX_FADV_DONTNEED)
                started = monotonic_ns()
                got = os.pread(fd, width, offset)
                elapsed.append(monotonic_ns() - started)
                assert got == PAYLOAD[offset:offset+width], (cpu, i, width)
            return first, monotonic_ns(), elapsed
    finally:
        os.sched_setaffinity(0, original)


def percentile(samples, pct):
    return sorted(samples)[(pct * len(samples) - 1) // 100]


def load(root, count, cpus, label, executor=None):
    cases = [(cpu, idx) for idx, cpu in enumerate(cpus)]
    n = count // len(cpus)
    if executor is not None:
        jobs = [executor.submit(parallel_reader, root, cpu, idx, n * 2)
                for cpu, idx in cases]
        rows = [job.result(timeout=12) for job in jobs]
        elapsed = max(r[1] for r in rows) - min(r[0] for r in rows)
        samples = [v for _, _, row in rows for v in row]
        spans = [(start, end) for start, end, _ in rows]
        assert max(start for start, _ in spans) < min(end for _, end in spans), spans
        return dict(arm=label, scenario='parallel', cpus=cpus,
                    reads_per_second=len(samples) * 1_000_000_000 / elapsed,
                    p95_ns=percentile(samples, 95))

    report = {}
    for width in (4096, len(PAYLOAD)):
        rows = [at_cpu(root, cpu, idx, n, width) for cpu, idx in cases]
        report[str(width)] = dict(p95_ns=percentile([v for _, _, row in rows for v in row], 95),
                                  per_cpu_p95_ns=[percentile(row, 95) for _, _, row in rows])
    return dict(arm=label, scenario='serial', cpus=cpus, **report)


_barrier = None


def init_client(barrier):
    global _barrier
    _barrier = barrier


def parallel_reader(root, cpu, index, count):
    return at_cpu(root, cpu, index, count, 4096, _barrier)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stock', type=Path)
    parser.add_argument('shared', type=Path)
    parser.add_argument('work', type=Path)
    parser.add_argument('--per-cpu', type=int, default=512)
    parser.add_argument('--rounds', type=int, default=3, choices=(1, 3))
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    stock, shared, work = (p.resolve(strict=True) for p in (args.stock, args.shared, args.work))
    cpus = sorted(os.sched_getaffinity(0))
    assert __debug__ and 2 <= len(cpus) <= 16 and args.per_cpu >= 32
    arms = [('classic', stock, 'classic'), ('stock', stock, 'ring'), ('shared', shared, 'ring')]
    if args.reverse:
        arms.reverse()
    context = mp.get_context('fork')
    for turn in range(args.rounds):
        order = arms[turn:] + arms[:turn]
        for label, binary, mode in order:
            for parallel in (False, True):
                count = args.per_cpu * len(cpus)
                if parallel:
                    barrier = context.Barrier(len(cpus))
                    with ProcessPoolExecutor(max_workers=len(cpus), mp_context=context,
                                             initializer=init_client, initargs=(barrier,)) as executor:
                        arm(binary, mode, count, work, partial(load, cpus=cpus, label=label,
                                                              executor=executor), len(cpus))
                else:
                    arm(binary, mode, count, work, partial(load, cpus=cpus, label=label), 2 * len(cpus))


if __name__ == '__main__':
    main()
