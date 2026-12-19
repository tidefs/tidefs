#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare repeated buffered tail reads on one file-backed Pool."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import statistics
import tempfile
import time

from run import Pool, configure, require_private_runtime

PAGE = 4096
OFFSET = 2 << 20
TAIL = 733
COUNT = 256
COUNTERS = ('hits', 'misses', 'window_hits', 'window_hit_bytes',
            'window_fills', 'window_fill_bytes', 'refused_fills')


def read_page(fd, expected, offset=OFFSET):
    os.posix_fadvise(fd, offset, PAGE, os.POSIX_FADV_DONTNEED)
    start = time.perf_counter_ns()
    assert os.pread(fd, PAGE, offset) == expected
    return time.perf_counter_ns() - start


def check_accounting(pool, tail, page=False):
    visible = pool.payload_residency(windows=int(tail) + int(page),
                                     window_bytes=TAIL * int(tail) + PAGE * int(page))
    if tail or page:
        cache = pool.status()['mounted_read_cache']
        [row] = cache['datasets']
        assert row['mount_residency'] == visible, cache
        assert row['retained_bytes'] == cache['retained_bytes'], cache


def check_growth(pool, expected, page=None):
    with pool.file.open('rb', buffering=0) as reader, pool.file.open('r+b', buffering=0) as writer:
        fd = reader.fileno()
        for _ in range(3):
            read_page(fd, expected)
        if page is not None:
            for _ in range(3):
                read_page(fd, page, OFFSET - PAGE)
        check_accounting(pool, True, page is not None)
        # The write starts in a different page. The old tail cannot
        # shorten the full page after sparse growth advances EOF.
        assert os.pwrite(writer.fileno(), b'x', OFFSET + PAGE + 9) == 1
        os.fsync(writer.fileno())
        check_accounting(pool, False)
        read_page(fd, expected + bytes(PAGE - len(expected)))
        os.ftruncate(writer.fileno(), OFFSET + TAIL - 53)
        os.fsync(writer.fileno())
        for _ in range(3):
            read_page(fd, expected[:-53])
        pool.payload_residency(windows=1, window_bytes=TAIL - 53)
    pool.export()
    pool.mount('reimport', '--options', 'noatime')
    check_accounting(pool, False)
    with pool.file.open('rb', buffering=0) as reader:
        read_page(reader.fileno(), expected[:-53])
    pool.export()


def compare_pair(pool, fd, trial, enabled, page, tail):
    sequence = [(OFFSET - PAGE, page), (OFFSET, tail)]
    # Each build uses both warm-up orders with the same offsets.
    prime = sequence[::-1] if trial >= 4 else sequence
    for pos, expected in prime:
        for _ in range(3):
            read_page(fd, expected, pos)
    check_accounting(pool, enabled, True)
    initial = pool.activity()
    durations = [[], []]
    for _ in range(COUNT):
        for index, (pos, expected) in enumerate(sequence):
            durations[index].append(read_page(fd, expected, pos))
    final = pool.activity()
    delta = {key: final[key] - initial[key] for key in COUNTERS}
    hits = COUNT * (1 + int(enabled))
    misses = COUNT * int(not enabled)
    assert delta == dict(hits=hits, misses=misses, window_hits=hits,
                         window_hit_bytes=COUNT * (PAGE + TAIL * int(enabled)),
                         window_fills=0, window_fill_bytes=0, refused_fills=misses), delta
    print(json.dumps(dict(trial=trial, enabled=enabled, requests=2 * COUNT, activity=delta,
                          page_median_ns=statistics.median(durations[0]),
                          tail_median_ns=statistics.median(durations[1]),
                          tail_p95_ns=sorted(durations[1])[(95 * COUNT - 1) // 100])), flush=True)


def refill_state(pool):
    cache = pool.status()['mounted_read_cache']
    return cache['activity'], cache['residency']['window_bytes'], cache['retained_bytes']


def check_refill(pool, name, body, *, adjacent, candidate, page_first):
    far = OFFSET - 5 * PAGE
    target = OFFSET - (1 if adjacent else 3) * PAGE
    keep = adjacent and candidate
    with (pool.mnt / name).open('rb', buffering=0) as reader:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)

        def exact(offset):
            read_page(fd, body[offset:offset + PAGE], offset)

        for offset in ((far, OFFSET) if page_first else (OFFSET, far)):
            for _ in range(3):
                exact(offset)
        start, window_bytes, charge = refill_state(pool)
        exact(target)
        first, first_bytes, first_charge = refill_state(pool)
        assert (first['misses'] - start['misses'], first['fills'] - start['fills']) == (1, 0)
        assert (first_bytes, first_charge) == (window_bytes, charge)
        exact(target)
        ready, new_bytes, new_charge = refill_state(pool)
        assert (ready['misses'] - first['misses'], ready['window_fills'] - first['window_fills']) == (1, 1)
        assert new_bytes - window_bytes == new_charge - charge == (0 if keep else -TAIL)
        exact(OFFSET)
        end, _, _ = refill_state(pool)
        tail_probe = {key: end[key] - ready[key] for key in ('hits', 'misses', 'window_fills')}
        assert (tail_probe['hits'], tail_probe['misses']) == (int(keep), int(not keep)), tail_probe
        return tail_probe


def run_adjacent_refill(before, after, scratch, *, reverse):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    with tempfile.TemporaryDirectory(prefix='adjacent-eof-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(before, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        pool.seed()
        files = [(f'tail-{i}', random.Random(i + 799).randbytes(OFFSET + TAIL)) for i in range(8)]
        pool.mount('seed-tails', '--options', 'noatime')
        for name, body in files:
            with (pool.mnt / name).open('xb') as writer:
                assert writer.write(body) == len(body)
                writer.flush()
                os.fsync(writer.fileno())
        pool.export()
        for cycle, candidate in enumerate((reverse, not reverse, not reverse, reverse)):
            pool.cli = after if candidate else before
            pool.mount(f'refill-{cycle}', '--options', 'noatime')
            for i, (name, body) in enumerate(files):
                adjacent = i % 2 == 0
                delta = check_refill(pool, name, body, adjacent=adjacent, candidate=candidate,
                                     page_first=i % 4 < 2)
                print(json.dumps(dict(cycle=cycle, candidate=candidate, adjacent=adjacent,
                                      file=name, tail_probe=delta)), flush=True)
            pool.export()
        pool.cli = after
        pool.mount('verify', '--read-only')
        for name, body in files:
            assert (pool.mnt / name).read_bytes() == body, name
        pool.export()
        pool.mount('grow-after-refill', '--options', 'noatime')
        name, body = files[0]
        check_refill(pool, name, body, adjacent=True, candidate=True, page_first=True)
        path = pool.mnt / name
        end = OFFSET + PAGE + 9
        with path.open('r+b', buffering=0) as writer:
            assert os.pwrite(writer.fileno(), b'x', end) == 1
            os.fsync(writer.fileno())
            check_accounting(pool, False)
            read_page(writer.fileno(), body[OFFSET:] + bytes(PAGE - TAIL))
        pool.export()
        pool.mount('verify-growth', '--read-only')
        assert path.read_bytes() == body + bytes(end - len(body)) + b'x'
        pool.export()
        print(json.dumps(dict(verified_files=len(files), sparse_growth_verified=True)), flush=True)


def run(before, after, scratch, control_only, paired):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    with tempfile.TemporaryDirectory(prefix='buffered-eof-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(before, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        pool.payload = random.Random(799).randbytes(OFFSET + TAIL)
        expected = pool.payload[OFFSET:]
        page = pool.payload[OFFSET - PAGE:OFFSET]
        pool.seed()
        order = (False,) if control_only else (False, True, True, False) * 2
        for trial, enabled in enumerate(order):
            pool.cli = after if enabled else before
            pool.mount(f'tail-{trial}', '--options', 'noatime')
            with pool.file.open('rb', buffering=0) as reader:
                fd = reader.fileno()
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                if paired:
                    compare_pair(pool, fd, trial, enabled, page, expected)
                else:
                    read_page(fd, expected)
                    after_first = pool.activity()
                    assert after_first['window_fills'] == 0, after_first
                    read_page(fd, expected)
                    check_accounting(pool, enabled)
                    initial = pool.activity()
                    assert initial['window_fills'] == int(enabled), initial
                    times = sorted(read_page(fd, expected) for _ in range(COUNT))
                    final = pool.activity()
                    delta = {key: final[key] - initial[key] for key in COUNTERS}
                    assert delta == dict(hits=COUNT * int(enabled), misses=COUNT * int(not enabled),
                                         window_hits=COUNT * int(enabled),
                                         window_hit_bytes=COUNT * TAIL * int(enabled),
                                         window_fills=0, window_fill_bytes=0, refused_fills=0), delta
                    print(json.dumps(dict(trial=trial, enabled=enabled, requests=COUNT, activity=delta,
                                          median_ns=statistics.median(times),
                                          p95_ns=times[(95 * COUNT - 1) // 100])), flush=True)
            pool.export()
        if not control_only:
            pool.cli = after
            pool.mount('mutation', '--options', 'noatime')
            check_growth(pool, expected, page if paired else None)
            print(json.dumps(dict(sparse_growth=True, truncate=True, reimport=True)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--control-only', action='store_true')
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--paired', action='store_true')
    modes.add_argument('--adjacent-refill', action='store_true')
    parser.add_argument('--reverse', action='store_true', help='reverse the adjacent-refill build order')
    args = parser.parse_args()
    assert __debug__
    before, after, scratch = (p.resolve(strict=True) for p in (args.before, args.after, args.scratch))
    if args.adjacent_refill:
        if args.control_only:
            parser.error('--adjacent-refill requires both builds')
        run_adjacent_refill(before, after, scratch, reverse=args.reverse)
    else:
        if args.reverse:
            parser.error('--reverse requires --adjacent-refill')
        run(before, after, scratch, args.control_only, args.paired)
