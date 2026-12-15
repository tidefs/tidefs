#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare fixed direct foreground work with one and two readers."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
from statistics import median
import tempfile
import threading
import time

spec = importlib.util.spec_from_file_location('overlap', Path(__file__).with_name('fixed-overlap-read.py'))
overlap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(overlap)
workload = overlap.workload
SPAN = overlap.SPAN
COUNT = 96


def measure(pool, body, callers):
    start = threading.Barrier(callers + 1, timeout=5)
    with ExitStack() as stack:
        fds = [os.open(pool.mnt / 'large', os.O_RDONLY | os.O_DIRECT) for _ in range(callers)]
        for fd in fds:
            stack.callback(os.close, fd)

        def reader(index):
            start.wait()
            samples = []
            for i in range(COUNT):
                offset = (2 * (i % 16) + index) * SPAN
                began = time.monotonic_ns()
                overlap.read(fds[index], offset, body)
                samples.append(time.monotonic_ns() - began)
            return samples

        with ThreadPoolExecutor(max_workers=callers) as workers:
            jobs = [workers.submit(reader, i) for i in range(callers)]
            began = time.monotonic_ns()
            start.wait()
            samples = sorted(t for job in jobs for t in job.result(timeout=30))
            elapsed = time.monotonic_ns() - began
    report = pool.status()['mounted_read_cache']
    assert report['history']['fixed_reads_pending'] == report['history']['pending_fills'] == 0, report
    assert report['retained_bytes'] == 0 and report['activity']['fills'] == 0, report
    activity = report['activity']
    deferred, busy = activity['fixed_reads_deferred'], activity['fixed_reads_inline_busy']
    assert deferred + busy == len(samples), (deferred, busy, len(samples))
    return dict(calls=len(samples), bytes_read=len(samples) * SPAN, elapsed_ns=elapsed,
                p50_ns=median(samples), p95_ns=samples[(95 * len(samples) - 1) // 100],
                deferred=deferred, inline_busy=busy)


def main(base, candidate, scratch):
    workload.require_private_runtime()
    workload.configure('one')
    roster = Path('/run/tidefs/worker-slots')
    roster.mkdir(mode=0o755)
    (roster / 'limit').write_text('3\n')
    for i in range(3):
        (roster / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='direct-second-unheld-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(base, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(SPAN)
        pool.seed()
        pool.mount('seed-large')
        body = random.Random(420).randbytes(32 * SPAN)
        with (pool.mnt / 'large').open('xb', buffering=0) as writer:
            assert writer.write(body) == len(body)
            os.fsync(writer.fileno())
        pool.export()
        builds = (('base', base), ('candidate', candidate))
        for seq in range(12):
            for label, cli in builds if seq % 2 == 0 else reversed(builds):
                pool.cli = cli
                for callers in (1, 2) if seq % 2 == 0 else (2, 1):
                    pool.mount(f'{seq}-{label}-{callers}', '--read-only', '--active-worker-limit', '3', '--options', 'noatime')
                    try:
                        result = measure(pool, body, callers)
                    finally:
                        pool.export()
                    print(json.dumps(dict(round=seq, build=label, callers=callers, **result)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('baseline', 'candidate', 'scratch'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    assert __debug__
    main(args.baseline.resolve(strict=True), args.candidate.resolve(strict=True), args.scratch.resolve(strict=True))
