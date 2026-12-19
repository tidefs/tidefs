#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check replacement of an adjacent pair on an overlapping buffered read."""

import argparse
import json
import os
from pathlib import Path
import random
import tempfile

from run import Pool, configure, require_private_runtime

PAGE = 4096
WIDTH = 2 * PAGE
FIELDS = ('hits', 'misses', 'window_fills', 'window_fill_bytes')


def snapshot(pool):
    cache = pool.status()['mounted_read_cache']
    payload = cache['residency']['window_bytes']
    assert cache['residency']['whole_file_bytes'] == 0, cache
    assert cache['retained_bytes'] == payload + cache['residency']['table_bytes'], cache
    return tuple(cache['activity'][k] for k in FIELDS), payload


def probe(pool, fd, body, page, width=WIDTH):
    before, old = snapshot(pool)
    offset = page * PAGE
    os.posix_fadvise(fd, offset, width, os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, width, offset) == body[offset:offset + width], (page, width)
    after, new = snapshot(pool)
    delta = tuple(y - x for x, y in zip(before, after, strict=True))
    return delta, new - old


def check(pool, file, body, *, right, gapped, candidate):
    low, high = (16, 20) if gapped else (16, 18)
    kept = high if right else low
    edge = high + 1 if right else low - 1
    expect_retained = candidate and not gapped
    with file.open('rb', buffering=0) as reader:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for page in ((low, high) if right else (high, low)):
            assert probe(pool, fd, body, page) == ((0, 1, 0, 0), 0)
            assert probe(pool, fd, body, page) == ((0, 1, 1, WIDTH), WIDTH)
        assert probe(pool, fd, body, kept) == ((1, 0, 0, 0), 0)
        assert probe(pool, fd, body, edge) == ((0, 1, 0, 0), 0)
        refill = probe(pool, fd, body, edge)
        assert refill == ((0, 1, 1, WIDTH), 0 if expect_retained else -WIDTH), refill
        revisit, _ = probe(pool, fd, body, kept)
        assert revisit[:2] == (int(expect_retained), int(not expect_retained)), revisit
    return dict(right=right, gapped=gapped, candidate=candidate, payload_change=refill[1],
                revisit=dict(zip(FIELDS, revisit, strict=True)))


def run(before, after, scratch, reverse):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    with tempfile.TemporaryDirectory(prefix='overlap-pair-', dir=scratch) as root:
        pool = Pool(before, Path(root) / 'pool', b's')
        try:
            pool.seed()
            files = [(f'pair-{i}', random.Random(i).randbytes(256 << 10)) for i in range(8)]
            pool.mount('seed-pairs', '--options', 'noatime')
            for name, body in files:
                with (pool.mnt / name).open('xb') as writer:
                    assert writer.write(body) == len(body)
                    writer.flush()
                    os.fsync(writer.fileno())
            pool.export()
            for arm, candidate in enumerate((reverse, not reverse, not reverse, reverse) if after else (False,)):
                pool.cli = after if candidate else before
                pool.mount(f'arm-{arm}', '--options', 'noatime')
                for i, (name, body) in enumerate(files):
                    row = check(pool, pool.mnt / name, body, right=i % 2 == 0,
                                gapped=i % 4 >= 2, candidate=candidate)
                    print(json.dumps(dict(arm=arm, file=name, **row)), flush=True)
                pool.export()
            if after:
                pool.cli = after
                pool.mount('mutate', '--options', 'noatime')
                name, body = files[0]
                path = pool.mnt / name
                check(pool, path, body, right=True, gapped=False, candidate=True)
                patch = b'edge'
                start = 19 * PAGE - 2
                end = 20 * PAGE + 17
                with path.open('r+b', buffering=0) as writer:
                    fd = writer.fileno()
                    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                    assert os.pwrite(fd, patch, start) == len(patch)
                    os.fsync(fd)
                    body = body[:start] + patch + body[start + len(patch):]
                    probe(pool, fd, body, 18)
                    os.ftruncate(fd, end)
                    os.fsync(fd)
                    body = body[:end]
                    probe(pool, fd, body, 19)
                files[0] = (name, body)
                pool.export()
            pool.mount('verify', '--read-only')
            for name, body in files:
                assert (pool.mnt / name).read_bytes() == body, name
            pool.export()
            print(json.dumps(dict(verified_files=len(files), checked_mutation=after is not None)), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('before', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--after', type=Path)
    parser.add_argument('--reverse', action='store_true')
    args = parser.parse_args()
    if args.reverse and args.after is None:
        parser.error('--reverse requires --after')
    assert __debug__
    run(args.before.resolve(strict=True), args.after.resolve(strict=True) if args.after else None,
        args.scratch.resolve(strict=True), args.reverse)
