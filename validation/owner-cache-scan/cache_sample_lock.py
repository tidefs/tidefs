#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure mounted read-cache snapshots with the diagnostic owner build."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import re
import tempfile
from time import perf_counter_ns

from concurrent_warm import tide_mount
from dense_status_poll import FULL, HOT, WIDTH, contents, scan, snapshot, warm


MARKER = re.compile(rb'^tidefs-cache-sample-lock (\d+)$', re.MULTILINE)


def probe(pool, log, occupancy, expected):
    start = perf_counter_ns()
    observed = snapshot(pool, occupancy)
    elapsed = perf_counter_ns() - start
    assert observed == expected, occupancy
    # The diagnostic logs after unlocking and before serving the response.
    # With one client request in flight, exactly one new line must match.
    [hold_ns] = MARKER.findall(log.read())
    hold_ns = int(hold_ns)
    assert 0 < hold_ns < elapsed, (hold_ns, elapsed)
    return hold_ns, elapsed


def run(cli, scratch, pairs):
    scan.require_private_runtime()
    scan.configure('two')
    with tempfile.TemporaryDirectory(prefix='cache-sample-lock-', dir=scratch) as root, ExitStack() as cleanup:
        pools = {}
        for occupancy in (HOT, FULL):
            pool = scan.Pool(cli, Path(root) / str(occupancy), b's')
            pools[occupancy] = pool
            cleanup.callback(pool.close)
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                for i in range(occupancy):
                    assert (mounted / f'entry-{i}').write_bytes(contents(i)) == WIDTH
        with ExitStack() as mounts:
            samples = {}
            for occupancy, pool in pools.items():
                point = mounts.enter_context(tide_mount(pool, 'measure'))
                warm(pool, [point / f'entry-{i}' for i in range(occupancy)], occupancy)
                expected = snapshot(pool, occupancy)
                log = mounts.enter_context((pool.row / 'measure.log').open('rb'))
                log.seek(0, 2)
                samples[occupancy] = log, expected
            for i in range(pairs):
                for occupancy in ((HOT, FULL) if i % 2 == 0 else (FULL, HOT)):
                    log, expected = samples[occupancy]
                    hold, elapsed = probe(pools[occupancy], log, occupancy, expected)
                    print(json.dumps(dict(pair=i, occupied_slots=occupancy,
                                          sample_ns=hold, client_ns=elapsed)), flush=True)
        for occupancy, pool in pools.items():
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                for i in range(occupancy):
                    assert (mounted / f'entry-{i}').read_bytes() == contents(i), i
    print(json.dumps(dict(verified_files=HOT + FULL)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--pairs', choices=(2, 32, 64), default=64, type=int)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.pairs)
