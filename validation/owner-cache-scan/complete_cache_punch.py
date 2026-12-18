#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare eviction and in-place refresh of complete reads after an alias punch."""

import argparse
from contextlib import ExitStack
import ctypes
import errno
import json
import mmap
import os
from pathlib import Path
import tempfile
from time import monotonic_ns

from alias_punch import OFFSET, PAGE, WIDTH, read, scan, verify_links
from cache_lifecycle import status
from concurrent_warm import cpu_steal, tide_mount
from mapped_alias_punch import mapped_page
from warm_timing import tracer

FALLOCATE = ctypes.CDLL(None, use_errno=True).fallocate64
FALLOCATE.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
FALLOCATE.restype = ctypes.c_int
COUNTERS = ('hits', 'hit_bytes', 'misses', 'fills', 'invalidations', 'evictions',
            'file_refreshes', 'file_refresh_bytes')
CASES = (('interior', OFFSET, PAGE), ('unaligned', OFFSET + 1, 17),
         ('oversized', OFFSET, 5 * PAGE), ('beyond-eof', WIDTH - PAGE, 2 * PAGE))


def punch(fd, offset, length):
    start = monotonic_ns()
    result = FALLOCATE(fd, 0x03, offset, length)  # PUNCH_HOLE | KEEP_SIZE
    elapsed = monotonic_ns() - start
    if result != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))
    return elapsed


def sample(pool):
    row = status(pool)
    cache = row['mounted_read_cache']
    assert row['mounted_cache_host_admission'] == 'reserved', row
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                     retired_activity_complete=True), cache
    assert cache['import_id'], cache
    return (row['pool_uuid'], cache['import_id']), cache['retained_bytes'], cache['activity']


def difference(before, after, **expected):
    assert before[0] == after[0], (before[0], after[0])
    delta = {key: after[2][key] - before[2][key] for key in COUNTERS}
    assert delta == (dict.fromkeys(COUNTERS, 0) | expected), (delta, expected)
    return delta


def check_case(pool, path, other, neighbor, case, retained, trace):
    label, offset, length = case
    body = scan.data(31)
    end = min(offset + length, WIDTH)
    expected = body[:offset] + bytes(end - offset) + body[end:]
    alias = path.with_suffix('.alias')
    with path.open('xb', buffering=0) as writer:
        assert writer.write(body) == WIDTH
        os.fsync(writer.fileno())
    os.link(path, alias)
    with ExitStack() as stack:
        reader = stack.enter_context(path.open('rb', buffering=0)).fileno()
        writer = stack.enter_context(alias.open('r+b', buffering=0)).fileno()
        verify_links(reader, writer, WIDTH)
        before = sample(pool)
        read(reader, body)
        warm = sample(pool)
        difference(before, warm, misses=1, fills=1)

        mapping = None
        if label == 'interior':
            mapping = stack.enter_context(mmap.mmap(reader, WIDTH, flags=mmap.MAP_SHARED,
                                                     prot=mmap.PROT_READ))
            assert mapping[:] == body
            assert not mapped_page(mapping, trace, body), 'expected warm Linux page before punch'
            warm = sample(pool)
            # Refusal through a read-only descriptor must not alter the copy.
            try:
                punch(reader, offset, length)
            except OSError as error:
                assert error.errno == errno.EBADF, error
            else:
                raise AssertionError('read-only punch succeeded')
            refused = sample(pool)
            difference(warm, refused)
            assert warm[1] == refused[1] and mapping[:] == body

        stolen, ticks = cpu_steal()['cpu']
        punch_ns = punch(writer, offset, length)
        punched = sample(pool)
        if retained:
            change = difference(warm, punched, file_refreshes=1, file_refresh_bytes=length)
            assert warm[1] == punched[1]
        else:
            change = difference(warm, punched, invalidations=1)
            assert warm[1] - punched[1] == WIDTH
        if mapping is not None:
            assert mapped_page(mapping, trace, expected), 'expected FUSE refault after punch'
            assert mapping[:] == expected
            assert not mapped_page(mapping, trace, expected), 'expected warm Linux page after refault'
            # Drop the mapping before page advice tests the owner path.
            mapping.close()
        verify_links(reader, writer, WIDTH)
        before_read = sample(pool)
        start = monotonic_ns()
        read(reader, expected)
        read_ns = monotonic_ns() - start
        after_read = sample(pool)
        if retained:
            result = difference(before_read, after_read, hits=1, hit_bytes=WIDTH)
        else:
            result = difference(before_read, after_read, misses=1, fills=1)
        assert after_read[1] == warm[1]
        read(other, neighbor)
        difference(after_read, sample(pool), hits=1, hit_bytes=WIDTH)
        end_stolen, end_ticks = cpu_steal()['cpu']
        os.fsync(writer)
    return expected, dict(case=label, retained=retained, punch_ns=punch_ns, checked_read_ns=read_ns,
                          publication=change, read_activity=result, cpu_ticks=end_ticks - ticks,
                          steal_ticks=end_stolen - stolen)


def run(control, candidate, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    neighbor = scan.data(32)
    with tempfile.TemporaryDirectory(prefix='complete-cache-punch-', dir=scratch) as root:
        pool = scan.Pool(control, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                with (mounted / 'neighbor').open('xb', buffering=0) as writer:
                    assert writer.write(neighbor) == WIDTH
                    os.fsync(writer.fileno())
            for i in range(rounds):
                order = (('control', control), ('candidate', candidate))
                if i % 2:
                    order = order[::-1]
                for name, cli in order:
                    pool.cli = cli
                    phase = f'{i}-{name}'
                    verified = []
                    with tide_mount(pool, phase) as mounted, tracer(False) as trace:
                        assert not os.statvfs(mounted).f_flag & os.ST_RDONLY
                        with (mounted / 'neighbor').open('rb', buffering=0) as reader:
                            read(reader.fileno(), neighbor)
                            for case in CASES[i:] + CASES[:i]:
                                path = mounted / f'{phase}-{case[0]}'
                                expected, data = check_case(pool, path, reader.fileno(), neighbor, case,
                                                            name == 'candidate' and case[0] in ('interior', 'unaligned'),
                                                            trace)
                                verified.append((path, expected))
                                print(json.dumps(dict(round=i, build=name, **data)), flush=True)
                    with tide_mount(pool, phase + '-verify', '--read-only') as mounted:
                        for path, want in verified:
                            with path.open('rb') as original, path.with_suffix('.alias').open('rb') as alias:
                                verify_links(original.fileno(), alias.fileno(), WIDTH)
                                assert original.read() == alias.read() == want
                        assert (mounted / 'neighbor').read_bytes() == neighbor
        finally:
            pool.close()
    print(json.dumps(dict(verified_paths=rounds * 2 * (2 * len(CASES) + 1))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('control', 'candidate', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(*(p.resolve(strict=True) for p in (args.control, args.candidate, args.scratch)), args.rounds)
