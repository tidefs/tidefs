#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check independent file handles across unlink, name reuse and last close."""

import argparse
import os
from pathlib import Path
import tempfile

from cache_lifecycle import scan
from concurrent_warm import tide_mount


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='open-ref-unlink-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        replacement = b'n' * len(pool.payload)
        try:
            pool.seed()
            with tide_mount(pool, 'unlink'):
                with pool.file.open('rb', buffering=0) as first, pool.file.open('rb', buffering=0) as second:
                    old = os.fstat(first.fileno()).st_ino
                    assert os.fstat(second.fileno()).st_ino == old
                    assert first.read() == second.read() == pool.payload
                    pool.file.unlink()
                    assert not pool.file.exists()
                    with pool.file.open('xb', buffering=0) as writer:
                        assert os.fstat(writer.fileno()).st_ino != old
                        assert writer.write(replacement) == len(replacement)
                        os.fsync(writer.fileno())
                    first.close()
                    assert os.fstat(second.fileno()).st_nlink == 0
                    assert os.pread(second.fileno(), len(pool.payload), 0) == pool.payload
                    assert pool.file.read_bytes() == replacement
                assert pool.file.read_bytes() == replacement
            with tide_mount(pool, 'verify', '--read-only'):
                assert pool.file.read_bytes() == replacement
        finally:
            pool.close()
    print('PASS: unlinked reader and reused name returned exact bytes', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
