#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare owner read refresh and write cost after bounded overwrites."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import tempfile
from time import monotonic_ns

from run import Pool, configure, require_private_runtime

spec = importlib.util.spec_from_file_location('demand', Path(__file__).with_name('writable-overlap-demand.py'))
demand = importlib.util.module_from_spec(spec)
spec.loader.exec_module(demand)
PAGE, OFFSETS = demand.PAGE, demand.OFFSETS
CASES = ('reopen-one', 'reopen-four', 'held-one', 'held-four', 'over-cap', 'growth')
EPOCHS = 4


def contents(pool, path, reader, body, touched, reverse):
    groups = [('untouched', [page for page in OFFSETS if page not in touched]), ('changed', touched)]
    if reverse:
        groups.reverse()
    if reader is None:
        with path.open('rb', buffering=0) as reopened:
            os.posix_fadvise(reopened.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            return contents(pool, path, reopened, body, touched, reverse)
    return {name: demand.read_group(pool, reader.fileno(), body, offsets, advised=False)
            for name, offsets in groups}


def observe(pool, body, mode, refresh, rng):
    path = pool.mnt / 'hot'
    held = mode.startswith('held-')
    keep = refresh and mode not in ('over-cap', 'growth')
    with ExitStack() as stack:
        writer = stack.enter_context(path.open('r+b', buffering=0)).fileno()
        prime = [demand.reopen_pass(pool, path, body, [])['untouched'] for _ in range(3)]
        n = len(OFFSETS)
        assert [p['window_hits'] for p in prime] == [0, 0, n], prime
        reader = None
        if held:
            reader = stack.enter_context(path.open('rb', buffering=0))
            os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            warm = contents(pool, path, reader, body, [], False)
            assert warm['untouched']['window_hits'] == n
        for epoch in range(EPOCHS):
            width = 4 if mode.endswith('-four') else 5 if mode == 'over-cap' else 1
            first = (epoch * 7) % (n - width + 1)
            start = len(body) + 37 if mode == 'growth' else (64 + first) * PAGE + 29
            data = rng.randbytes((width - 1) * PAGE + 8)
            end = start + len(data)
            touched = [offset for offset in OFFSETS if offset < end and start < offset + PAGE]
            assert len(touched) == (0 if mode == 'growth' else width)
            assert body[start:end] != data
            before = demand.invalidation.report(pool)
            expected_before = n if epoch == 0 or keep or not held else 0
            assert before['residency']['windows'] == expected_before, before
            tick = monotonic_ns()
            written = os.pwrite(writer, data, start)
            write_ns = monotonic_ns() - tick
            assert written == len(data)
            tick = monotonic_ns()
            os.fsync(writer)
            sync_ns = monotonic_ns() - tick
            body = body[:start].ljust(start, b'\0') + data + body[end:]
            after = demand.invalidation.report(pool)
            assert after['residency']['windows'] == (n if keep else 0), after
            assert after['retained_bytes'] == (before['retained_bytes'] if keep else 0), after
            groups = [contents(pool, path, reader, body, touched, (lap + epoch) % 2 == 1) for lap in range(2)]
            for lap, counts in enumerate(groups):
                for g in counts.values():
                    requested = g['calls']
                    expected = ((0, 0, 0) if held else (requested, 0, 0) if keep else
                                (0, requested, requested if lap else 0))
                    assert tuple(g[key] for key in ('window_hits', 'misses', 'window_fills')) == expected, counts
            if mode == 'growth':
                with path.open('rb', buffering=0) as check:
                    assert os.fstat(check.fileno()).st_size == len(body)
                    assert os.pread(check.fileno(), len(data) + 1, start) == data
            yield dict(epoch=epoch, windows_before=expected_before, windows_after=after['residency']['windows'],
                       retained_bytes=after['retained_bytes'], write_ns=write_ns, sync_ns=sync_ns, passes=groups), body


def main(base, candidate, scratch, rounds):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='writable-refresh-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(base, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        body = random.Random(420).randbytes(1 << 20)
        rng = random.Random(421)
        pool.mount('seed-refresh', '--options', 'noatime')
        with (pool.mnt / 'hot').open('xb', buffering=0) as writer:
            assert writer.write(body) == len(body)
            os.fsync(writer.fileno())
        pool.export()
        pair = (('base', base), ('candidate', candidate))
        for seq in range(rounds):
            rotated = CASES[seq % len(CASES):] + CASES[:seq % len(CASES)]
            for i, mode in enumerate(rotated):
                for name, binary in (pair if (i + seq) % 2 == 0 else pair[::-1]):
                    pool.cli = binary
                    pool.mount(f'{seq}-{mode}-{name}', '--options', 'noatime')
                    try:
                        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                        for row, body in observe(pool, body, mode, name == 'candidate', rng):
                            print(json.dumps(dict(round=seq, mode=mode, build=name, **row)), flush=True)
                    finally:
                        pool.export()
        pool.mount('verify', '--read-only')
        try:
            assert (pool.mnt / 'hot').read_bytes() == body
        finally:
            pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 13), default=3)
    args = parser.parse_args()
    assert __debug__
    main(args.baseline.resolve(strict=True), args.candidate.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
