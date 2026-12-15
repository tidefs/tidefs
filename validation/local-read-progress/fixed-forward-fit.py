#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise a forward read fill with room for fewer than eight pages."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, ROOT, configure, require_private_runtime

PAGE, CHUNK = 4096, 128 << 10
FILLERS, FILLER_BYTES = 170, 96 << 10
PAYLOAD = random.Random(543).randbytes(3 * CHUNK + 97)
OFFSET = CHUNK + PAGE


def populate(path, data):
    with path.open('xb', buffering=0) as writer:
        assert writer.write(data) == len(data)
        os.fsync(writer.fileno())


def check_forward_stats(pool, cache, expected):
    lines = [line.strip() for line in pool.status(text=True).splitlines()]
    [activity] = [line for line in lines if line.startswith('activity since import: ')]
    dataset_activity = [line for line in lines if line.startswith(f'{ROOT}: ') and ', active mounts: ' in line]
    rows = [row['mount_activity'] for row in cache['datasets'] if row['dataset_id'] == ROOT]
    assert len(rows) == len(dataset_activity)
    for row, text in [(cache['activity'], activity), *zip(rows, dataset_activity)]:
        fields = dict(token.split('=', 1) for token in text.split() if '=' in token)
        for key, value in expected.items():
            if value is None:
                assert key not in row and key not in fields, (row, fields)
            else:
                assert row[key] == value and fields[key] == str(value), (row, fields, expected)


def run(pool, name, candidate, padding, *, check_stats=False, check_first_hits=False, pages=4):
    pool.mount(name, '--read-only', '--active-worker-limit', '3')
    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    fresh = {
        'forward_fill_attempts': 0, 'forward_fill_fallbacks': 0,
        'forward_extra_offered_bytes': 0, 'forward_extra_retained_bytes': 0,
    }
    if check_stats or check_first_hits:
        if check_stats and not candidate:
            fresh = dict.fromkeys(fresh)
        if check_first_hits:
            fresh['forward_extra_pages_first_hit'] = 0 if candidate else None
        check_forward_stats(pool, pool.status()['mounted_read_cache'], fresh)
    with ExitStack() as stack:
        hot = stack.enter_context(pool.file.open('rb', buffering=0)).fileno()
        target = stack.enter_context((pool.mnt / 'target').open('rb', buffering=0)).fileno()
        for f in (hot, target):
            os.posix_fadvise(f, 0, 0, os.POSIX_FADV_RANDOM)
        assert os.pread(hot, PAGE, 0) == pool.payload
        for i in range(FILLERS):
            f = stack.enter_context((pool.mnt / f'fill-{i}').open('rb', buffering=0)).fileno()
            assert os.pread(f, FILLER_BYTES, 0) == bytes([i]) * FILLER_BYTES

        def snapshot():
            return pool.status()['mounted_read_cache']

        seeded = snapshot()
        assert seeded['residency']['whole_files'] == 1 + FILLERS, seeded
        room = seeded['dataset_limit_bytes'] - seeded['retained_bytes']
        n = room // PAGE - pages
        assert n in padding, (n, room)
        f = stack.enter_context((pool.mnt / f'pad-{n}').open('rb', buffering=0)).fileno()
        assert os.pread(f, n * PAGE, 0) == padding[n]
        before = snapshot()
        assert before['residency']['whole_files'] == 2 + FILLERS, before
        room = before['dataset_limit_bytes'] - before['retained_bytes']
        funded = room // PAGE
        assert funded == pages, (funded, room)

        def read(at, fd, data):
            os.posix_fadvise(fd, at, PAGE, os.POSIX_FADV_DONTNEED)
            start = time.monotonic_ns()
            got = os.pread(fd, PAGE, at)
            elapsed = time.monotonic_ns() - start
            assert got == data
            return elapsed

        for _ in range(2):
            read(0, hot, pool.payload)
            read(OFFSET, target, PAYLOAD[OFFSET:OFFSET + PAGE])
        filled = snapshot()
        want = funded if candidate or check_stats or check_first_hits else 1
        assert filled['residency']['window_bytes'] == want * PAGE, (room, want, filled)
        assert filled['retained_bytes'] == before['retained_bytes'] + want * PAGE, (before, filled)
        assert filled['retained_bytes'] <= before['dataset_limit_bytes'], filled
        if check_first_hits:
            check_forward_stats(pool, filled, {'forward_extra_pages_first_hit': 0 if candidate else None})
        elapsed = sum(read(at, target, PAYLOAD[at:at + PAGE])
                      for at in range(OFFSET + PAGE, OFFSET + 8 * PAGE, PAGE))
        after = snapshot()
        for key in ('evictions', 'sibling_grants', 'sibling_evictions', 'window_trims'):
            assert after['activity'][key] == before['activity'][key], (key, before, after)
        assert after['residency']['whole_files'] == before['residency']['whole_files'], after
        assert after['history']['pending_fills'] == after['history']['fixed_reads_pending'] == 0, after
        hits = after['activity']['window_hits'] - before['activity']['window_hits']
        misses = after['activity']['misses'] - before['activity']['misses']
        assert (hits, misses) == (want - 1, 10 - want), (hits, misses, after)
        if check_stats:
            assert any(row['dataset_id'] == ROOT for row in after['datasets']), after
            expected = {
                'forward_fill_attempts': 1, 'forward_fill_fallbacks': int(want == 1),
                'forward_extra_offered_bytes': 7 * PAGE, 'forward_extra_retained_bytes': (want - 1) * PAGE,
            }
            check_forward_stats(pool, after, expected if candidate else dict.fromkeys(expected))
        if check_first_hits:
            first = {'forward_extra_pages_first_hit': want - 1 if candidate else None}
            assert any(row['dataset_id'] == ROOT for row in after['datasets']), after
            check_forward_stats(pool, after, first)
            # Repeat an extra page through the owner. A second hit on it
            # must not accrue another first touch.
            if want > 1:
                at = OFFSET + PAGE
                read(at, target, PAYLOAD[at:at + PAGE])
                repeated = snapshot()
                assert repeated['activity']['window_hits'] == after['activity']['window_hits'] + 1, repeated
                check_forward_stats(pool, repeated, first)
        assert os.pread(target, PAGE, len(PAYLOAD) - 97) == PAYLOAD[-97:]
        assert os.pread(target, PAGE, len(PAYLOAD)) == b''
    pool.export()
    return dict(pages=want, room_bytes=room, hits=hits, misses=misses, nearby_ns=elapsed)


def main(args):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and 1 <= args.rounds <= 6
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='fixed-forward-fit-', dir=args.scratch) as root, ExitStack() as stack:
        pool = Pool(args.before, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        pool.payload = b'Warm cache and no other work.' * 100
        # Keep file IDs stable across compared fresh read-only imports.
        pool.seed()
        pool.mount('seed-files')
        for i in range(FILLERS):
            populate(pool.mnt / f'fill-{i}', bytes([i]) * FILLER_BYTES)
        padding = {n: bytes([n]) * (n * PAGE) for n in range(1, 16)}
        for n, data in padding.items():
            populate(pool.mnt / f'pad-{n}', data)
        populate(pool.mnt / 'target', PAYLOAD)
        pool.export()
        for trial in range(args.rounds):
            choices = [('before', args.before), ('after', args.after)]
            for label, cli in choices if trial % 2 == 0 else reversed(choices):
                if cli is not None:
                    pool.cli = cli
                    for pages in ((4, 1) if args.forward_stats or args.forward_first_hits else (4,)):
                        result = run(pool, f'{trial}-{label}-{pages}', label == 'after', padding,
                                     check_stats=args.forward_stats, check_first_hits=args.forward_first_hits,
                                     pages=pages)
                        print(json.dumps(dict(build=label, round=trial, **result)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'scratch'):
        p.add_argument(name, type=Path)
    p.add_argument('--rounds', type=int, default=4)
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--forward-stats', action='store_true', help='use the prefix-fill build as BEFORE')
    mode.add_argument('--forward-first-hits', action='store_true', help='use the forward-fill activity build as BEFORE')
    args = p.parse_args()
    args.before = args.before.resolve(strict=True)
    args.after = None if args.after == Path('-') else args.after.resolve(strict=True)
    main(args)
