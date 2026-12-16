#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check a warmed inode after punching a hole through its other hard link."""

import argparse
import ctypes
from contextlib import ExitStack
import json
import os
from pathlib import Path
import tempfile

from concurrent_warm import tide_mount
from fixed_page_drop import sample, scan

PAGE = 4096
OFFSET = 5 * PAGE
WIDTH = scan.WIDTH
KEYS = ('hits', 'hit_bytes', 'misses', 'fills', 'invalidations', 'evictions')


def punch(fd):
    fallocate = ctypes.CDLL(None, use_errno=True).fallocate64
    fallocate.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
    fallocate.restype = ctypes.c_int
    keep_size, punch_hole = 0x01, 0x02
    if fallocate(fd, keep_size | punch_hole, OFFSET, PAGE) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def read(fd, expected):
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
    os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
    got = os.pread(fd, WIDTH + 1, 0)
    assert got == expected, (fd, len(got), len(expected), got[OFFSET:OFFSET + 16].hex())
    assert os.pread(fd, 1, WIDTH) == b''


def check(pool, phase, before, *, hits=0, fills=0, invalidations=0):
    uuid, charge, stats = sample(pool)
    assert uuid == before[0]
    delta = {key: stats[key] - before[2][key] for key in KEYS}
    assert delta == dict(hits=hits, hit_bytes=hits * WIDTH, misses=fills, fills=fills,
                         invalidations=invalidations, evictions=0), (phase, delta)
    print(json.dumps(dict(phase=phase, charge=charge, activity=delta)), flush=True)
    return uuid, charge, stats


def verify_links(first, second, width):
    a, b = os.fstat(first), os.fstat(second)
    assert (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino), (a, b)
    assert a.st_nlink == b.st_nlink == 2 and a.st_size == b.st_size == width, (a, b)


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    body, neighbor = scan.data(31), scan.data(32)
    assert body[OFFSET:OFFSET + PAGE] != bytes(PAGE)
    expected = body[:OFFSET] + bytes(PAGE) + body[OFFSET + PAGE:]
    with tempfile.TemporaryDirectory(prefix='alias-punch-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                for name, payload in [('original', body), ('neighbor', neighbor)]:
                    with (mounted / name).open('xb', buffering=0) as writer:
                        assert writer.write(payload) == WIDTH
                        os.fsync(writer.fileno())
            with tide_mount(pool, 'punch') as mounted, ExitStack() as stack:
                assert not os.statvfs(mounted).f_flag & os.ST_RDONLY
                original = mounted / 'original'
                alias = mounted / 'alias'
                reader = stack.enter_context(original.open('rb', buffering=0)).fileno()
                other = stack.enter_context((mounted / 'neighbor').open('rb', buffering=0)).fileno()
                before = sample(pool)
                assert before[1] == 0
                read(reader, body)
                read(other, neighbor)
                state = check(pool, 'warm two inodes', before, fills=2)
                assert state[1] >= 2 * WIDTH
                os.link(original, alias)
                writer = stack.enter_context(alias.open('r+b', buffering=0)).fileno()
                verify_links(reader, writer, WIDTH)
                read(writer, body)
                linked = check(pool, 'alias reads the existing copy', state, hits=1)
                assert linked[1] == state[1]
                punch(writer)
                punched = check(pool, 'hole punch drops only the target copy', linked, invalidations=1)
                assert linked[1] - punched[1] == WIDTH
                verify_links(reader, writer, WIDTH)
                read(other, neighbor)
                unaffected = check(pool, 'neighbor still hits', punched, hits=1)
                assert unaffected[1] == punched[1]
                read(reader, expected)
                refilled = check(pool, 'original descriptor refills', unaffected, fills=1)
                assert refilled[1] == linked[1]
                read(writer, expected)
                assert check(pool, 'alias hits the updated copy', refilled, hits=1)[1] == refilled[1]
                os.fsync(writer)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                with (mounted / 'original').open('rb') as a, (mounted / 'alias').open('rb') as b:
                    verify_links(a.fileno(), b.fileno(), WIDTH)
                    assert a.read() == b.read() == expected
                assert (mounted / 'neighbor').read_bytes() == neighbor
        finally:
            pool.close()
    print(json.dumps(dict(verified_paths=3)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'scratch'):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
