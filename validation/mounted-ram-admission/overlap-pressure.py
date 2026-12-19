#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count both sides of an overlapping window refill under byte pressure."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import subprocess
import tempfile

from run import Pool, configure, require_private_runtime

PAGE = 4096
WIDTH = 2 * PAGE
WHOLE = 128 << 10
CAP = 16 << 20
MODES = ('fits-all', 'one-page', 'two-pages', 'evicts-all')
FIELDS = ('hits', 'misses', 'fills', 'fill_bytes', 'evictions', 'evicted_bytes',
          'refused_fills', 'scan_bypasses', 'window_trims', 'window_trim_bytes')


def sample(pool):
    cache = pool.status()['mounted_read_cache']
    assert cache['dataset_limit_bytes'] == CAP
    assert cache['sampling']['sampled_mounts'] == 1 and cache['sampling']['unavailable_mounts'] == 0
    assert cache['buffered_manifest_bytes'] == 0
    now = cache['residency']
    charge = cache['retained_bytes']
    assert charge == now['whole_file_bytes'] + now['window_bytes'] + now['table_bytes'] <= CAP
    return cache['activity'], now, charge


def read(fd, expected, offset=0):
    os.posix_fadvise(fd, offset, len(expected), os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, len(expected), offset) == expected, (fd, offset, len(expected))


def open_reader(stack, pool, name):
    fd = stack.enter_context((pool.mnt / name).open('rb', buffering=0)).fileno()
    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
    return fd


def prime(stack, pool, ballast, body, left):
    first = open_reader(stack, pool, 'whole-0')
    for i, contents in enumerate(ballast):
        if i == 0:
            read(first, contents)
        else:
            with ExitStack() as temporary:
                read(open_reader(temporary, pool, f'whole-{i}'), contents)
    fd = open_reader(stack, pool, 'edge')

    def window(page):
        offset = page * PAGE
        read(fd, body[offset:offset + WIDTH], offset)

    cold, preferred = (18, 16) if left else (16, 18)
    for page in (cold, cold, preferred, preferred, preferred):
        window(page)
    activity, live, charge = sample(pool)
    assert live['whole_files'] == len(ballast) and live['whole_file_bytes'] == len(ballast) * WHOLE
    assert live['windows'] == 2 and live['window_bytes'] == 2 * WIDTH
    assert activity['hits'] == 1 and activity['misses'] == len(ballast) + 4
    assert activity['fills'] == len(ballast) + 2 and activity['evictions'] == 0
    return window, first, charge


def trial(pool, ballast, body, mode, entrant, opening_charge, build, left):
    with ExitStack() as stack:
        window, first, charge = prime(stack, pool, ballast, body, left)
        assert charge == opening_charge, (charge, opening_charge)
        next_fd = open_reader(stack, pool, mode)
        start, _, _ = sample(pool)

        def step(action, hits, misses, fills, fill_bytes, evicted=0, trimmed=0):
            nonlocal start
            action()
            counts, now, charged = sample(pool)
            observed = {key: counts[key] - start[key] for key in FIELDS}
            expected = dict(hits=hits, misses=misses, fills=fills, fill_bytes=fill_bytes,
                            evictions=int(evicted > 0), evicted_bytes=evicted,
                            refused_fills=0, scan_bypasses=0, window_trims=int(trimmed > 0),
                            window_trim_bytes=trimmed)
            assert observed == expected, (mode, build, left, observed, expected)
            start = counts
            return dict(activity=observed, charge=charged, window_bytes=now['window_bytes'])

        edge_page, preferred = (15, 16) if left else (19, 18)
        after = build != 'before'
        learn = step(lambda: window(edge_page), 0, 1, 0, 0)
        assert learn['charge'] == charge
        edge = step(lambda: window(edge_page), 0, 1, 1, WIDTH)
        assert edge['charge'] == charge - (0 if after else WIDTH)
        short = mode in ('one-page', 'two-pages')
        evicts = mode == 'evicts-all' or (short and build == 'shift')
        trimmed = PAGE * (1 if mode == 'one-page' else 2) if short and build == 'reclaim' else 0
        add = step(lambda: read(next_fd, entrant), 0, 1, 1, len(entrant), WHOLE if evicts else 0, trimmed)
        assert add['window_bytes'] == edge['window_bytes'] - trimmed, add
        victim = step(lambda: read(first, ballast[0]), int(not evicts), int(evicts), int(evicts),
                      WHOLE if evicts else 0, WHOLE if evicts else 0)
        # Probe the preferred window after the competing reader returns. A
        # stock refill replaces an equal-size window, not the competitor.
        revisit = step(lambda: window(preferred), int(after), int(not after), int(not after),
                       0 if after else WIDTH)
        entrant_again = step(lambda: read(next_fd, entrant), 1, 0, 0, 0)
        # A two-page trim deliberately drops part of the incoming edge.
        # Probe it separately so the six-step pressure totals stay comparable.
        edge_hit = after and trimmed < WIDTH
        edge_again = step(lambda: window(edge_page), int(edge_hit), int(not edge_hit), 0, 0)
        return dict(opening_charge=charge, entrant_bytes=len(entrant),
                    incoming_edge_revisit=edge_again,
                    phases=dict(learn=learn, edge=edge, entrant=add, whole_revisit=victim,
                                window_revisit=revisit, entrant_revisit=entrant_again))


def seed_files(pool, files):
    for name, body in files.items():
        with (pool.mnt / name).open('xb') as writer:
            assert writer.write(body) == len(body)
    subprocess.run(['sync', '-f', pool.mnt], check=True, timeout=120)


def run(before, after, scratch, reverse, reclaim):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    rng = random.Random(373)
    ballast = [rng.randbytes(WHOLE) for _ in range(127)]
    body = rng.randbytes(256 << 10)
    initial = {f'whole-{i}': data for i, data in enumerate(ballast)} | {'edge': body}
    with tempfile.TemporaryDirectory(prefix='overlap-pressure-', dir=scratch) as root:
        pool = Pool(before, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-ballast', '--options', 'noatime')
            seed_files(pool, initial)
            pool.export()
            pool.mount('size', '--options', 'noatime')
            with ExitStack() as stack:
                _, _, opening_charge = prime(stack, pool, ballast, body, False)
            headroom = CAP - opening_charge
            rounded = headroom // PAGE * PAGE
            # Leave a page for table growth when admitting a new inode.
            widths = (rounded - PAGE, rounded, rounded + PAGE, rounded + 3 * PAGE)
            assert 0 < widths[0] < widths[1] <= headroom < widths[2] <= headroom + WIDTH < widths[3] <= WHOLE
            entrants = {mode: rng.randbytes(size) for mode, size in zip(MODES, widths, strict=True)}
            seed_files(pool, entrants)
            pool.export()
            binaries = {'before': before, 'shift': after}
            if reclaim:
                binaries['reclaim'] = reclaim
            order = tuple(binaries)
            if reverse:
                order = order[::-1]
            for arm, build in enumerate(order + order[::-1]):
                pool.cli = binaries[build]
                left = (arm >= len(order)) != reverse
                modes = MODES if (arm + reverse) % 2 == 0 else MODES[::-1]
                for mode in modes:
                    pool.mount(f'arm-{arm}-{mode}', '--options', 'noatime')
                    result = trial(pool, ballast, body, mode, entrants[mode], opening_charge, build, left)
                    print(json.dumps(dict(arm=arm, build=build, left=left, mode=mode, **result)), flush=True)
                    pool.export()
                pool.mount(f'verify-{arm}', '--read-only')
                for name, data in (initial | entrants).items():
                    assert (pool.mnt / name).read_bytes() == data, name
                pool.export()
                print(json.dumps(dict(arm=arm, verified_files=len(initial) + len(entrants))), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--reverse', action='store_true')
    parser.add_argument('--reclaim', type=Path)
    args = parser.parse_args()
    assert __debug__
    run(*(p.resolve(strict=True) for p in (args.before, args.after, args.scratch)), args.reverse,
        args.reclaim.resolve(strict=True) if args.reclaim else None)
