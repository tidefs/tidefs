#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Keep a mapped reader valid while closing unrelated files on Linux FUSE."""

import argparse
import mmap
from pathlib import Path
import tempfile

from cache_lifecycle import scan
from concurrent_warm import seed, tide_mount
from fixed_remount_timing import tide_remount, verify

FILES = 129


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='mmap-registry-retirement-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            with tide_remount(pool, 'fixed-mmap') as mounted:
                guard = mounted / 'entry-0'
                with guard.open('rb', buffering=0) as source:
                    mapping = mmap.mmap(source.fileno(), len(bodies[0]), access=mmap.ACCESS_READ)
                with mapping:
                    assert mapping[:] == bodies[0]
                    for i, body in enumerate(bodies[1:], 1):
                        assert (mounted / f'entry-{i}').read_bytes() == body, i
                    assert guard.read_bytes() == mapping[:] == bodies[0]
                assert guard.read_bytes() == bodies[0]
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                verify(mounted, bodies)
        finally:
            pool.close()
    print(f'PASS: exact mapped guard and {FILES} files after fresh import', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
