#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count owner reads of untouched windows during repeated writes and reader reopens."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import tempfile

from run import Pool, configure, require_private_runtime

spec = importlib.util.spec_from_file_location('invalidation', Path(__file__).with_name('writable-invalidation.py'))
invalidation = importlib.util.module_from_spec(spec)
spec.loader.exec_module(invalidation)
PAGE, OFFSETS = invalidation.PAGE, invalidation.OFFSETS
EPOCHS = 4


def read_group(pool, fd, body, offsets, advised):
    start = invalidation.report(pool)['activity']
    for offset in offsets:
        if advised:
            os.posix_fadvise(fd, offset, PAGE, os.POSIX_FADV_DONTNEED)
        assert os.pread(fd, PAGE, offset) == body[offset:offset + PAGE], offset
    after = invalidation.report(pool)['activity']
    counts = {key: after[key] - start[key] for key in invalidation.KEYS}
    assert 0 <= counts['hits'] + counts['misses'] <= len(offsets), counts
    assert counts['hits'] == counts['window_hits'] and counts['fills'] == counts['window_fills'], counts
    if advised:
        assert counts['hits'] + counts['misses'] == len(offsets), counts
    return dict(calls=len(offsets), **counts)


def observe(pool, body, advised, width, rng):
    path = pool.mnt / 'hot'
    with path.open('rb', buffering=0) as reader, path.open('r+b', buffering=0) as writer:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        prime = [invalidation.measure(pool, fd, body) for _ in range(3)]
        n = len(OFFSETS)
        assert prime[2]['window_hits'] == prime[2]['windows'] == n, prime
        results = []
        for epoch in range(EPOCHS):
            # Rotate the write across the warm cluster. A single write can
            # start and end inside different pages without changing EOF.
            page = 64 + (7 * epoch) % (n - width + 1)
            offset = page * PAGE + 29
            data = rng.randbytes((width - 1) * PAGE + 8)
            stop = offset + len(data)
            assert data != body[offset:stop]
            changed = [p for p in OFFSETS if p < stop and offset < p + PAGE]
            untouched = [p for p in OFFSETS if p not in changed]
            assert len(changed) == width
            before = invalidation.report(pool)['residency']['windows']
            assert os.pwrite(writer.fileno(), data, offset) == len(data)
            os.fsync(writer.fileno())
            body = body[:offset] + data + body[stop:]
            after = invalidation.report(pool)['residency']['windows']
            assert after == 0, after
            groups = [('untouched', untouched), ('changed', changed)]
            passes = [dict((name, read_group(pool, fd, body, offsets, advised))
                           for name, offsets in (groups if (epoch + lap) % 2 == 0 else groups[::-1]))
                      for lap in range(2)]
            if advised:
                assert before == n
                for lap, counts in enumerate(passes):
                    for group in counts.values():
                        assert group['misses'] == group['calls'] and group['hits'] == 0, group
                        assert group['fills'] == (group['calls'] if lap else 0), group
            results.append(dict(epoch=epoch, windows_before=before, windows_after=after, passes=passes))
        return body, results


def reopen_pass(pool, path, body, touched, reverse=False):
    groups = [('untouched', [page for page in OFFSETS if page not in touched]), ('changed', touched)]
    if reverse:
        groups.reverse()
    with path.open('rb', buffering=0) as reader:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        windows = invalidation.report(pool)['residency']['windows']
        samples = {name: read_group(pool, fd, body, offsets, advised=False) for name, offsets in groups}
        return dict(windows_at_open=windows, **samples)


def observe_reopens(pool, body, mode, rng):
    path = pool.mnt / 'hot'
    with path.open('r+b', buffering=0) as writer:
        # Warm the owner with ordinary reopens, not with page-discard advice.
        prime = [reopen_pass(pool, path, body, [])['untouched'] for _ in range(3)]
        assert [p['window_hits'] for p in prime] == [0, 0, len(OFFSETS)], prime
        results = []
        for epoch in range(EPOCHS):
            width = 4 if mode == 'overlap-four' else 1
            first = (7 * epoch) % (len(OFFSETS) - width + 1)
            offset = ((64 + first) * PAGE if mode.startswith('overlap') else 17 * PAGE) + 29
            data = rng.randbytes((width - 1) * PAGE + 8)
            stop = offset + len(data)
            touched = [] if mode == 'none' else [p for p in OFFSETS if p < stop and offset < p + PAGE]
            assert len(touched) == (width if mode.startswith('overlap') else 0)
            before = invalidation.report(pool)['residency']['windows']
            assert before == len(OFFSETS), before
            if mode != 'none':
                assert data != body[offset:stop]
                assert os.pwrite(writer.fileno(), data, offset) == len(data)
                body = body[:offset] + data + body[stop:]
            os.fsync(writer.fileno())
            after = invalidation.report(pool)['residency']['windows']
            passes = [reopen_pass(pool, path, body, touched, reverse=(epoch + lap) % 2 == 1)
                      for lap in range(2)]
            results.append(dict(epoch=epoch, windows_before=before, windows_after=after, passes=passes))
        return body, results


def main(cli, scratch, rounds, reader_reopen):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='writable-overlap-demand-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        body = random.Random(420).randbytes(1 << 20)
        rng = random.Random(421)
        pool.mount('seed-ranges', '--options', 'noatime')
        with (pool.mnt / 'hot').open('xb', buffering=0) as writer:
            assert writer.write(body) == len(body)
            os.fsync(writer.fileno())
        pool.export()
        cases = (('none', 'disjoint', 'overlap-one', 'overlap-four') if reader_reopen else
                 ((False, 1), (False, 4), (True, 1), (True, 4)))
        for seq in range(rounds):
            for case in cases[seq % 4:] + cases[:seq % 4]:
                pool.mount(f'{seq}-{case}', '--options', 'noatime')
                try:
                    assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
                    if reader_reopen:
                        body, rows = observe_reopens(pool, body, case, rng)
                        keys = dict(mode=case)
                    else:
                        advised, width = case
                        body, rows = observe(pool, body, advised, width, rng)
                        keys = dict(advised=advised, width=width)
                finally:
                    pool.export()
                for row in rows:
                    print(json.dumps(dict(round=seq, **keys, **row)), flush=True)
        pool.mount('verify', '--read-only')
        try:
            assert (pool.mnt / 'hot').read_bytes() == body
        finally:
            pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reader-reopen', action='store_true', help='Reopen only the reader before each pass')
    parser.add_argument('--rounds', type=int, choices=range(1, 13), default=4)
    args = parser.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reader_reopen)
