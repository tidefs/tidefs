#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check owner-cache readback around a mounted Linux range copy."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import tempfile

from run import Pool, configure, require_private_runtime

PAGE = 4096


def run(cli, scratch):
    require_private_runtime()
    configure('one')
    src = random.Random(211).randbytes(4 * PAGE)
    dst = random.Random(212).randbytes(4 * PAGE)
    updated = dst[:PAGE] + src[2 * PAGE:3 * PAGE] + dst[2 * PAGE:]
    with tempfile.TemporaryDirectory(prefix='range-copy-', dir=scratch) as root:
        pool = Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-files', '--options', 'noatime')
            for name, body in [('src', src), ('dst', dst)]:
                with (pool.mnt / name).open('xb', buffering=0) as writer:
                    assert writer.write(body) == len(body)
                    os.fsync(writer.fileno())
            pool.export()
            pool.mount('copy', '--options', 'noatime')

            def report():
                detail = pool.status()['mounted_read_cache']
                assert detail['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                                   retired_activity_complete=True), detail
                return detail

            def read(fd, expected):
                os.posix_fadvise(fd, 0, len(expected), os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, len(expected), 0) == expected

            with ExitStack() as stack:
                s = stack.enter_context((pool.mnt / 'src').open('rb', buffering=0)).fileno()
                r = stack.enter_context((pool.mnt / 'dst').open('rb', buffering=0)).fileno()
                w = stack.enter_context((pool.mnt / 'dst').open('r+b', buffering=0)).fileno()
                for fd, body in [(s, src), (r, dst)]:
                    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                    read(fd, body)
                warm = report()
                for fd, body in [(s, src), (r, dst)]:
                    read(fd, body)
                before = report()
                assert before['activity']['hits'] - warm['activity']['hits'] == 2, before
                assert before['residency']['whole_files'] == 2, before
                assert os.copy_file_range(s, w, PAGE, 2 * PAGE, PAGE) == PAGE
                copied = report()
                assert copied['activity']['invalidations'] - before['activity']['invalidations'] == 1, copied
                assert copied['residency']['whole_files'] == 1, copied
                read(s, src)
                read(r, updated)
                after = report()
                assert after['activity']['hits'] - copied['activity']['hits'] == 1, after
                assert after['activity']['misses'] - copied['activity']['misses'] == 1, after
                assert os.pread(r, 1, len(dst)) == b''
                os.fsync(w)
            pool.export()
            pool.mount('verify', '--read-only')
            assert (pool.mnt / 'src').read_bytes() == src
            assert (pool.mnt / 'dst').read_bytes() == updated
            pool.export()
        finally:
            pool.close()
    print(json.dumps(dict(copied_bytes=PAGE, invalidations=1, source_hits=1, destination_misses=1,
                          verified_files=2)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
