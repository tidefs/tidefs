#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure mirror reconciliation on small files with large hole-punch ranges."""

import argparse
import ctypes
import json
import os
from pathlib import Path
import re
import tempfile
from time import monotonic_ns

from concurrent_warm import tide_mount
from fixed_page_drop import sample, scan

PAGE = 4096
LENGTHS = (PAGE, 1 << 30, 32 << 30)
PATTERN = bytes((0x75,)) * PAGE + bytes((0x89,)) * PAGE
PUNCHED = PATTERN[:PAGE] + bytes(PAGE)


def read(fd, expected):
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
    os.posix_fadvise(fd, 0, len(expected), os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, len(expected) + 1, 0) == expected


def punch(fd, length):
    fallocate = ctypes.CDLL(None, use_errno=True).fallocate64
    fallocate.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
    fallocate.restype = ctypes.c_int
    start = monotonic_ns()
    result = fallocate(fd, 0x03, PAGE, length)  # PUNCH_HOLE | KEEP_SIZE
    elapsed = monotonic_ns() - start
    if result != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))
    return elapsed


def check_activity(before, after, *, hits=0, fills=0, invalidations=0):
    assert before[0] == after[0], (before, after)
    expected = dict(hits=hits, hit_bytes=hits * len(PATTERN), fills=fills, misses=fills,
                    invalidations=invalidations, evictions=0)
    delta = {key: after[2][key] - before[2][key] for key in expected}
    assert delta == expected, (delta, expected)


def measure(pool, fd, length, phase, index):
    before = sample(pool)
    read(fd, PATTERN)
    filled = sample(pool)
    check_activity(before, filled, fills=1)
    read(fd, PATTERN)
    warm = sample(pool)
    check_activity(filled, warm, hits=1)
    assert warm[1] == filled[1]
    elapsed = punch(fd, length)
    dropped = sample(pool)
    check_activity(warm, dropped, invalidations=1)
    assert warm[1] - dropped[1] >= len(PATTERN)
    assert os.fstat(fd).st_size == len(PATTERN)
    read(fd, PUNCHED)
    refilled = sample(pool)
    check_activity(dropped, refilled, fills=1)
    assert refilled[1] == warm[1]
    read(fd, PUNCHED)
    check_activity(refilled, sample(pool), hits=1)
    os.fsync(fd)

    log = (pool.row / f'{phase}.log').read_text()
    clear = re.findall(r'clear-dirty end ino=\d+ mode=0x3 elapsed_ms=(\d+)', log)
    engine = re.findall(r'fallocate engine end .*status=ok errno=None elapsed_ms=(\d+)', log)
    assert len(clear) == len(engine) == index + 1, log
    return dict(range_bytes=length, pages=length // PAGE, clear_ms=int(clear[-1]),
                engine_ms=int(engine[-1]), elapsed_ns=elapsed)


def run(control, candidate, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='punch-walk-', dir=scratch) as root:
        pool = scan.Pool(control, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.env['TIDEFS_FUSE_OP_DIAGNOSTICS'] = '1'
            for round_ in range(rounds):
                arms = (('control', control), ('candidate', candidate))
                if round_ % 2:
                    arms = arms[::-1]
                shift = round_ % len(LENGTHS)
                lengths = LENGTHS[shift:] + LENGTHS[:shift]
                for name, cli in arms:
                    pool.cli = cli
                    phase = f'{round_}-{name}'
                    paths = [pool.mnt / f'{phase}-{i}' for i in range(len(lengths))]
                    with tide_mount(pool, phase):
                        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                        for i, (path, length) in enumerate(zip(paths, lengths)):
                            with path.open('x+b', buffering=0) as writer:
                                assert writer.write(PATTERN) == len(PATTERN)
                                os.fsync(writer.fileno())
                                result = measure(pool, writer.fileno(), length, phase, i)
                            print(json.dumps(dict(round=round_, build=name, **result)), flush=True)
                    with tide_mount(pool, f'{phase}-verify', '--read-only'):
                        assert all(path.read_bytes() == PUNCHED for path in paths)
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=rounds * 2 * len(LENGTHS))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('control', 'candidate', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(*(p.resolve(strict=True) for p in (args.control, args.candidate, args.scratch)), args.rounds)
