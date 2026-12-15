#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure the owner-cache cost of a small overwrite outside hot ranges."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from statistics import median
import tempfile
import time

from run import Pool, configure, require_private_runtime

PAGE = 4096
OFFSETS = tuple((64 + (23 * i) % 32) * PAGE for i in range(32))
DISJOINT = 17 * PAGE + 29
OVERLAP = OFFSETS[7] + 29
KEYS = ('hits', 'misses', 'fills', 'window_hits', 'window_fills')


def report(pool):
    sample = pool.status()['mounted_read_cache']
    assert sample['sampling']['unavailable_mounts'] == 0, sample
    assert sample['sampling']['sampled_mounts'] == 1, sample
    return sample


def measure(pool, fd, body):
    before = report(pool)
    samples = []
    for offset in OFFSETS:
        os.posix_fadvise(fd, offset, PAGE, os.POSIX_FADV_DONTNEED)
        start = time.monotonic_ns()
        got = os.pread(fd, PAGE, offset)
        samples.append(time.monotonic_ns() - start)
        assert got == body[offset:offset + PAGE], (offset, len(got))
    final = report(pool)
    activity = {key: final['activity'][key] - before['activity'][key] for key in KEYS}
    assert activity['hits'] + activity['misses'] == len(OFFSETS), activity
    return dict(**activity, windows=final['residency']['windows'], retained_bytes=final['retained_bytes'],
                p50_ns=median(samples), p95_ns=sorted(samples)[(95 * len(samples) - 1) // 100])


def patch(writer, offset, body, seq):
    replacement = f'update{seq:02}'.encode()
    assert replacement != body[offset:offset + len(replacement)]
    assert os.pwrite(writer, replacement, offset) == len(replacement)
    os.fsync(writer)
    return body[:offset] + replacement + body[offset + len(replacement):]


def observe(pool, label, hot, other, seq):
    with ExitStack() as stack:
        reader = stack.enter_context((pool.mnt / 'hot').open('rb', buffering=0)).fileno()
        writers = {name: stack.enter_context((pool.mnt / name).open('r+b', buffering=0)).fileno()
                   for name in ('hot', 'other')}
        os.posix_fadvise(reader, 0, 0, os.POSIX_FADV_RANDOM)
        prime = [measure(pool, reader, hot) for _ in range(3)]
        assert prime[2]['window_hits'] == len(OFFSETS) == prime[2]['windows'], prime
        before = report(pool)
        if label == 'none':
            os.fsync(writers['hot'])
        elif label == 'sibling':
            other = patch(writers['other'], DISJOINT, other, seq)
        else:
            hot = patch(writers['hot'], DISJOINT if label == 'disjoint' else OVERLAP, hot, seq)
        after = report(pool)
        passes = [measure(pool, reader, hot) for _ in range(3)]
        keep = label in ('none', 'sibling')
        expected = [len(OFFSETS)] * 3 if keep else [0, 0, len(OFFSETS)]
        assert [p['window_hits'] for p in passes] == expected, passes
        assert after['residency']['windows'] == (len(OFFSETS) if keep else 0), after
        assert after['retained_bytes'] == (before['retained_bytes'] if keep else 0), after
        return hot, other, dict(windows_before=before['residency']['windows'], windows_after=after['residency']['windows'],
                                retained_before=before['retained_bytes'], retained_after=after['retained_bytes'],
                                pread_after=passes)


def main(cli, scratch, rounds):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='writable-invalidation-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        hot = random.Random(420).randbytes(1 << 20)
        other = random.Random(421).randbytes(1 << 20)
        pool.mount('seed-ranges', '--options', 'noatime')
        for name, body in (('hot', hot), ('other', other)):
            with (pool.mnt / name).open('xb', buffering=0) as writer:
                assert writer.write(body) == len(body)
                os.fsync(writer.fileno())
        pool.export()
        cases = ('none', 'sibling', 'disjoint', 'overlap')
        for seq in range(rounds):
            for label in cases[seq % 4:] + cases[:seq % 4]:
                # Use distinct small bytes on each round so every write changes data.
                pool.mount(f'{seq}-{label}', '--options', 'noatime')
                try:
                    assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                    hot, other, result = observe(pool, label, hot, other, seq)
                finally:
                    pool.export()
                print(json.dumps(dict(round=seq, mode=label, **result)), flush=True)
        pool.mount('verify', '--read-only')
        try:
            assert (pool.mnt / 'hot').read_bytes() == hot
            assert (pool.mnt / 'other').read_bytes() == other
        finally:
            pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 13), default=8)
    args = parser.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
