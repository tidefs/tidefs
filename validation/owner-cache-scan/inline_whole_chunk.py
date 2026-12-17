#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check ordinary whole, partial and sparse reads before and after import."""

import argparse
import json
import os
from pathlib import Path
import tempfile

from concurrent_warm import tide_mount
from warm_timing import scan, WIDTH


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    a, b = scan.data(1), scan.data(2)
    files = {'whole': a, 'tail': a[:-1537], 'dense': a + b + a[:123],
             'sparse': a + bytes(WIDTH) + b[:123], 'hole': bytes(WIDTH)}
    with tempfile.TemporaryDirectory(prefix='inline-whole-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(WIDTH)
        try:
            pool.seed()
            with tide_mount(pool, 'seed-control') as mount:
                for name, data in files.items():
                    with (mount / name).open('xb', buffering=0) as writer:
                        if name == 'sparse':
                            assert os.pwrite(writer.fileno(), a, 0) == WIDTH
                            assert os.pwrite(writer.fileno(), b[:123], 2 * WIDTH) == 123
                        elif name == 'hole':
                            os.ftruncate(writer.fileno(), len(data))
                        else:
                            assert writer.write(data) == len(data)
                        os.fsync(writer.fileno())
            checked = 0
            for options in ((), ('--read-only',)):
                with tide_mount(pool, 'check-rw' if not options else 'check-ro', *options) as mount:
                    for name, data in files.items():
                        with (mount / name).open('rb', buffering=0) as reader:
                            fd = reader.fileno()
                            assert os.fstat(fd).st_size == len(data)
                            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                            for offset, length in ((0, len(data) + WIDTH), (0, 4096),
                                                   (WIDTH - 4096, 8192), (len(data), 4096)):
                                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                                assert os.pread(fd, length, offset) == data[offset:offset + length], (name, offset, length)
                                checked += 1
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=len(files), checked_reads=checked)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__ and os.uname().machine == 'x86_64' and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
