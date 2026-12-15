#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare whole-file cache refresh with eviction on writable reader reopens."""

import argparse
from pathlib import Path
from contextlib import ExitStack
import json
import os
import random
import tempfile
from time import monotonic_ns

from run import Pool, configure, require_private_runtime

SIZE = 64 * 1024
CASES = ('overwrite', 'over-cap', 'append', 'truncate')
EPOCHS = 4
COUNTERS = ('hits', 'misses', 'fills', 'window_hits', 'window_refreshes',
            'file_refreshes', 'file_refresh_bytes', 'invalidations')


def sample(pool):
    status = pool.status()
    report = status['mounted_read_cache']
    assert status['mounted_cache_host_admission'] == 'reserved', status
    assert report['sampling']['unavailable_mounts'] == 0 and report['sampling']['sampled_mounts'] == 1, report
    return report


def activity(cache):
    return {k: cache['activity'].get(k, 0) for k in COUNTERS}


def check_text(pool, ops, copied):
    lines = pool.status(text=True).splitlines()
    [total] = [line for line in lines if 'activity since import:' in line]
    [dataset] = [line for line in lines if 'active mounts:' in line]
    for key in (f'file_refreshes={ops}', f'file_refresh_bytes={copied}'):
        assert key in total.split() and key in dataset.split(), (total, dataset)


def read_file(path, body):
    with path.open('rb', buffering=0) as reader:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        start = monotonic_ns()
        result = os.pread(fd, len(body) + 1, 0)
        duration = monotonic_ns() - start
        assert result == body and os.fstat(fd).st_size == len(body), (len(result), len(body), path)
        return duration


def mutate(writer, path, body, mode, epoch, rng):
    data = rng.randbytes(8)
    if mode == 'append':
        with path.open('ab', buffering=0) as append:
            assert append.write(data) == len(data)
            os.fsync(append.fileno())
        return body + data
    if mode == 'truncate':
        size = len(body) - len(data)
        os.ftruncate(writer, size)
        os.fsync(writer)
        return body[:size]
    if mode == 'over-cap':
        data = rng.randbytes(16 * 1024 + 1)
    offset = len(body) - len(data) if epoch % 2 == 0 else 2048 + 17 * epoch
    stop = offset + len(data)
    assert data != body[offset:stop]
    assert os.pwrite(writer, data, offset) == len(data)
    os.fsync(writer)
    return body[:offset] + data + body[stop:]


def observe(pool, start, mode, refresh, seed):
    path = pool.mnt / 'hot'
    rng = random.Random(seed)
    body = start
    # Keep one writer open so its close does not cause a separate eviction.
    with path.open('r+b', buffering=0) as writer:
        for _ in range(2):
            read_file(path, body)
        keep = refresh and mode == 'overwrite'
        for epoch in range(EPOCHS if mode == 'overwrite' else 1):
            before = sample(pool)
            assert before['residency']['whole_files'] == 1 and before['residency']['whole_file_bytes'] == len(body), before
            assert before['residency']['windows'] == 0, before
            body = mutate(writer.fileno(), path, body, mode, epoch, rng)
            after = sample(pool)
            delta = {key: activity(after)[key] - value for key, value in activity(before).items()}
            assert delta == dict.fromkeys(COUNTERS, 0) | dict(file_refreshes=int(keep),
                         file_refresh_bytes=8 * int(keep), invalidations=int(not keep)), delta
            assert after['retained_bytes'] == (before['retained_bytes'] if keep else 0), after
            if keep:
                assert after['residency'] == before['residency'], after
                check_text(pool, epoch + 1, (epoch + 1) * 8)
            reads = []
            for i in range(2):
                ns = read_file(path, body)
                now = sample(pool)
                read = {key: activity(now)[key] - value for key, value in activity(after).items()}
                hot = keep or i > 0
                assert read == dict.fromkeys(COUNTERS, 0) | dict(hits=int(hot), misses=int(not hot), fills=int(not hot)), read
                assert now['residency']['whole_files'] == 1 and now['residency']['whole_file_bytes'] == len(body), now
                reads.append(dict(pread_ns=ns, hits=read['hits'], misses=read['misses']))
                after = now
            yield dict(epoch=epoch, charge_before=before['retained_bytes'], kept=keep,
                       copied=delta['file_refresh_bytes'], reads=reads), body


def run(base, candidate, scratch, rounds):
    require_private_runtime()
    configure('one')
    seed = random.Random(420).randbytes(SIZE)
    with tempfile.TemporaryDirectory(prefix='complete-refresh-', dir=scratch) as root, ExitStack() as cleanup:
        pool = Pool(base, Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        pool.seed()
        for seq in range(rounds):
            for i, mode in enumerate(CASES[seq % len(CASES):] + CASES[:seq % len(CASES)]):
                pair = (('base', base), ('candidate', candidate))
                for name, binary in (pair if (i + seq) % 2 == 0 else pair[::-1]):
                    pool.cli = binary
                    tag = f'{seq}-{mode}-{name}'
                    pool.mount(tag, '--options', 'noatime')
                    try:
                        path = pool.mnt / 'hot'
                        with path.open('wb', buffering=0) as f:
                            assert f.write(seed) == len(seed)
                            os.fsync(f.fileno())
                        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                        for row, body in observe(pool, seed, mode, name == 'candidate', 421 + seq):
                            print(json.dumps(dict(round=seq, mode=mode, build=name, **row)), flush=True)
                    finally:
                        pool.export()
                    pool.mount(tag + '-verify', '--read-only')
                    try:
                        assert (pool.mnt / 'hot').read_bytes() == body
                    finally:
                        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 7), default=2)
    args = parser.parse_args()
    assert __debug__
    run(args.baseline.resolve(strict=True), args.candidate.resolve(strict=True),
        args.scratch.resolve(strict=True), args.rounds)
