#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Distinguish Linux page hits, owner probes, and direct reads in cache status."""

import argparse
import fcntl
import json
import mmap
import os
from pathlib import Path
import tempfile
from time import monotonic_ns

from cache_lifecycle import scan, status
from concurrent_warm import tide_mount
from warm_timing import WIDTH, capture, fuse_intervals, tracer


def sample(pool):
    report = status(pool)
    cache = report['mounted_read_cache']
    assert report['mounted_cache_host_admission'] == 'reserved', report
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                     retired_activity_complete=True), cache
    assert cache['import_id'], cache
    return (report['pool_uuid'], cache['import_id']), cache


def check(pool, trace, buffer, fd, body, phase, *, requests, hits=0, fills=0):
    identity, before = sample(pool)
    buffer[:] = bytes(WIDTH)
    with capture(trace):
        start = monotonic_ns()
        size = os.preadv(fd, [buffer], 0)
        end = monotonic_ns()
    assert size == WIDTH and buffer[:] == body, (phase, size)
    joins = fuse_intervals((trace / 'trace').read_text(), [(start, end)], allow_page_hits=True)
    assert sum(request is not None for request in joins) == requests, (phase, joins)
    final_identity, after = sample(pool)
    assert final_identity == identity, (phase, identity, final_identity)
    expected = dict(hits=hits, hit_bytes=hits * WIDTH, misses=fills, fills=fills,
                    fill_bytes=fills * WIDTH, evictions=0, invalidations=0, refused_fills=0)
    delta = {key: after['activity'][key] - before['activity'][key] for key in expected}
    assert delta == expected, (phase, delta, expected)
    if fills:
        assert before['retained_bytes'] == 0 and after['retained_bytes'] >= WIDTH, (phase, after)
    else:
        assert before['retained_bytes'] == after['retained_bytes'], (phase, before, after)
        old = before['residency'].copy()
        if hits:
            # The first owner hit moves the same resident bytes up one chance.
            assert (old['zero_chance_bytes'], old['one_chance_bytes']) == (WIDTH, 0), (phase, old)
            old.update(zero_chance_bytes=0, one_chance_bytes=WIDTH)
        assert old == after['residency'], (phase, old, after['residency'])
    paths = {key: after['activity'][key] - before['activity'][key]
             for key in after['activity'] if key.startswith('fixed_reads_')
             and after['activity'][key] != before['activity'][key]}
    print(json.dumps(dict(phase=phase, fuse_reads=requests, activity=delta,
                          retained_bytes=after['retained_bytes'], fixed_read_path=paths)), flush=True)


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    body = scan.data(12)
    with tempfile.TemporaryDirectory(prefix='read-counter-boundary-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                with (mounted / 'target').open('xb', buffering=0) as writer:
                    assert writer.write(body) == WIDTH
                    os.fsync(writer.fileno())
            with tide_mount(pool, 'fixed', '--read-only') as mounted, tracer(False) as trace:
                assert os.statvfs(mounted).f_flag & os.ST_RDONLY
                path = mounted / 'target'
                direct = os.open(path, os.O_RDONLY | os.O_DIRECT)
                try:
                    with path.open('rb', buffering=0) as reader, mmap.mmap(-1, WIDTH) as buffer:
                        fd = reader.fileno()
                        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                        check(pool, trace, buffer, direct, body, 'direct before any fill', requests=1)
                        check(pool, trace, buffer, fd, body, 'cold buffered', requests=1, fills=1)
                        check(pool, trace, buffer, fd, body, 'Linux page hit', requests=0)
                        check(pool, trace, buffer, direct, body, 'direct with both caches warm', requests=1)
                        flags = fcntl.fcntl(fd, fcntl.F_GETFL)
                        fcntl.fcntl(fd, fcntl.F_SETFL, flags | os.O_DIRECT)
                        assert fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_DIRECT
                        check(pool, trace, buffer, fd, body, 'direct on buffered handle', requests=1)
                        fcntl.fcntl(fd, fcntl.F_SETFL, flags)
                        assert not fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_DIRECT
                        os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
                        check(pool, trace, buffer, fd, body, 'buffered after discard', requests=1, hits=1)
                finally:
                    os.close(direct)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                assert (mounted / 'target').read_bytes() == body
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=1)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('tidefs', 'scratch'):
        parser.add_argument(arg, type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
