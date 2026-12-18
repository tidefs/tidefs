#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Distinguish clean Linux page discard from TideFS owner-cache loss."""

import argparse
import json
import os
from pathlib import Path
import tempfile
from time import monotonic_ns

from cache_lifecycle import scan, status
from concurrent_warm import seed, tide_mount
from fixed_remount_timing import tide_remount, verify
from warm_timing import WIDTH, capture, fuse_intervals, tracer


FILES = 16
KEYS = ('hits', 'hit_bytes', 'misses', 'fills', 'evictions', 'invalidations')


def sample(pool):
    report = status(pool)
    cache = report['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                     retired_activity_complete=True), cache
    assert report['mounted_cache_host_admission'] == 'reserved', report
    return report['pool_uuid'], cache['retained_bytes'], cache['activity']


def check(pool, trace, bodies, phase, expected_reads, hits, fills):
    before_uuid, before_bytes, before = sample(pool)
    times = []
    with capture(trace):
        for i, body in enumerate(bodies):
            with (pool.mnt / f'entry-{i}').open('rb', buffering=0) as reader:
                fd = reader.fileno()
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                start = monotonic_ns()
                got = os.pread(fd, WIDTH, 0)
                times.append((start, monotonic_ns()))
                assert got == body, (phase, i)
    observed = fuse_intervals((trace / 'trace').read_text(), times, allow_page_hits=True)
    actual_reads = [i for i, request in enumerate(observed) if request is not None]
    assert actual_reads == expected_reads, (phase, actual_reads, expected_reads)
    after_uuid, after_bytes, after = sample(pool)
    assert after_uuid == before_uuid
    delta = {key: after[key] - before[key] for key in KEYS}
    assert delta == dict(hits=hits, hit_bytes=hits * WIDTH, misses=fills, fills=fills,
                         evictions=0, invalidations=0), (phase, delta)
    if fills:
        assert before_bytes == 0 and after_bytes >= FILES * WIDTH, (phase, before_bytes, after_bytes)
    else:
        assert before_bytes == after_bytes and after_bytes >= FILES * WIDTH, (phase, before_bytes, after_bytes)
    print(json.dumps(dict(phase=phase, checked_reopens=len(bodies), fuse_reads=actual_reads,
                          retained_bytes=after_bytes, activity=delta)), flush=True)


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='fixed-page-drop-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            with tide_remount(pool, 'fixed') as mounted, tracer(False) as trace:
                assert os.statvfs(mounted).f_flag & os.ST_RDONLY
                check(pool, trace, bodies, 'cold remount', list(range(FILES)), 0, FILES)
                check(pool, trace, bodies, 'warm pages', [], 0, 0)
                for residue in (0, 1):
                    selected = list(range(residue, FILES, 2))
                    before = sample(pool)
                    for i in selected:
                        with (mounted / f'entry-{i}').open('rb', buffering=0) as reader:
                            os.posix_fadvise(reader.fileno(), 0, WIDTH, os.POSIX_FADV_DONTNEED)
                    assert sample(pool) == before
                    check(pool, trace, bodies, f'discard {residue}', selected, len(selected), 0)
                    check(pool, trace, bodies, f'rewarmed {residue}', [], 0, 0)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                verify(mounted, bodies)
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=FILES)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'scratch'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
