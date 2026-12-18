#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check whether a one-pass scan evicts a partially warm, byte-limited cache."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from statistics import median
import sys
import tempfile

from interleaved import (HOT, WIDTH, Pool, advised, configure, contents, delta, pread,
                         require_private_runtime, seed)

WARM = HOT - HOT // 8
MODES = ('all-warm', 'mixed')
UNEQUAL_TAIL = 2 * (HOT - WARM)


def sample(pool):
    status = pool.status()
    r = status['mounted_read_cache']
    assert status['mounted_cache_host_admission'] == 'reserved', status
    assert r['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), r
    assert (r['limit_bytes'], r['dataset_limit_bytes']) == (32 << 20, 16 << 20), r
    if r['datasets']:
        [ds] = r['datasets']
        assert ds['mount_activity'] == r['activity'] and ds['mount_residency'] == r['residency'], r
    else:
        assert r['retained_bytes'] == 0, r
    return r


def phase(pool, trial, build, mode, name, readers, bodies, order):
    before = sample(pool)
    times = sorted(pread(readers[i], bodies[i]) for i in order)
    after = sample(pool)
    counters = delta(after['activity'], before['activity'])
    counters.update({k: v - before['activity'][k] for k, v in after['activity'].items()
                     if k.startswith('diagnostic_')})
    assert counters['hits'] + counters['misses'] == len(times), counters
    assert after['retained_bytes'] <= after['dataset_limit_bytes'], after
    print(json.dumps(dict(trial=trial, build=build, mode=mode, phase=name, reads=len(times), counters=counters,
                          retained_bytes=after['retained_bytes'], residency=after['residency'],
                          sum_ns=sum(times), p50_ns=median(times),
                          p95_ns=times[(95 * len(times) - 1) // 100])), flush=True)
    return counters, after


def observe(pool, trial, build, mode, hot, cold, expect_uniform, handoff):
    with ExitStack() as stack:
        readers = [advised(stack.enter_context((pool.mnt / f'{kind}-{i}').open('rb', buffering=0)))
                   for kind, group in (('hot', hot), ('cold', cold)) for i in range(len(group))]
        assert sample(pool)['retained_bytes'] == 0
        original = list(range(HOT))
        if mode == 'unequal-tail':
            original = list(range(WARM)) + list(range(HOT, len(hot)))
        frequent = range(HOT if mode == 'all-warm' else WARM)
        incoming = range(len(hot), len(hot) + len(cold))
        bodies = hot + cold
        demanded = list(range(WARM))
        random.Random(420 + trial).shuffle(demanded)
        returning = list(incoming)
        random.Random(440 + trial).shuffle(returning)

        def read(name, order):
            return phase(pool, trial, build, mode, name, readers, bodies, order)

        fill, _ = read('fill', original)
        assert (fill['misses'], fill['fills'], fill['evictions']) == (len(original), len(original), 0), fill
        for i in range(2):
            warmed, before = read(f'warm-{i + 1}', frequent)
            assert (warmed['hits'], warmed['fills'], warmed['evictions']) == (len(frequent), 0, 0), warmed
        r = before['residency']
        assert r['whole_files'] == len(original) and r['windows'] == 0, r
        assert (r['two_chance_bytes'], r['zero_chance_bytes']) == (len(frequent) * WIDTH, (HOT - len(frequent)) * WIDTH), r
        assert r['whole_file_bytes'] == HOT * WIDTH, r
        assert before['retained_bytes'] <= 16 << 20 < before['retained_bytes'] + WIDTH, before
        scan, _ = read('scan', incoming)
        assert scan['misses'] == HOT, scan
        hot, _ = read('hot-return', demanded)
        if mode == 'all-warm':
            assert (scan['fills'], scan['scan_bypasses'], scan['evictions']) == (0, HOT, 0), scan
            assert hot['hits'] == WARM, hot
        elif mode == 'mixed' and (build == 'candidate' or expect_uniform):
            skipped = WARM - (HOT - WARM)
            assert (scan['fills'], scan['scan_bypasses'], scan['evictions']) == (HOT - skipped, skipped, HOT - skipped), scan
            assert hot['hits'] == WARM, hot
        elif mode == 'unequal-tail' and (build == 'candidate' or handoff):
            assert (scan['fills'], scan['scan_bypasses'], scan['evictions']) == (0, HOT, 0), scan
            assert hot['hits'] == WARM, hot
        returned, _ = read('scan-return', returning)
        if mode == 'unequal-tail' and (build == 'candidate' or handoff):
            assert (returned['hits'], returned['fills'], returned['scan_bypasses']) == (0, HOT, 0), returned
        reused, _ = read('scan-reuse', returning)
        if mode == 'unequal-tail' and handoff:
            expected = 0 if build == 'candidate' else HOT - WARM
            assert (reused['misses'], reused['fills'], reused['scan_bypasses']) == (expected, expected, 0), reused
        elif mode == 'unequal-tail' and build == 'candidate':
            # Aging the hot head can leave early scan fills ahead of it.
            # Require bounded refills and an all-hit pass after this one.
            assert (reused['misses'] <= HOT - WARM
                    and reused['fills'] == reused['misses']
                    and reused['scan_bypasses'] == 0), reused
        else:
            assert reused['hits'] == HOT, reused
        steady, _ = read('scan-steady', returning)
        assert steady['hits'] == HOT, steady


def run(cli, scratch, rounds, candidate, unequal_tail, handoff):
    require_private_runtime()
    configure('one')
    hot, cold = [[contents(kind, i) for i in range(HOT)] for kind in ('hot', 'cold')]
    modes = ('mixed', 'unequal-tail') if unequal_tail else MODES
    if unequal_tail:
        hot += [contents('short-tail', i)[:WIDTH // 2] for i in range(UNEQUAL_TAIL)]
    with tempfile.TemporaryDirectory(prefix='mixed-byte-scan-', dir=scratch) as root, ExitStack() as cleanup:
        pool = Pool(cli, Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        seed(pool, hot, cold)
        builds = (('base', cli),) if candidate is None else (('base', cli), ('candidate', candidate))
        for trial in range(rounds):
            for mode in modes if trial % 2 == 0 else modes[::-1]:
                for build, binary in builds if (trial + modes.index(mode)) % 2 == 0 else builds[::-1]:
                    pool.cli = binary
                    pool.mount(f'{trial}-{mode}-{build}', '--options', 'noatime')
                    try:
                        observe(pool, trial, build, mode, hot, cold, unequal_tail, handoff)
                    finally:
                        pool.export()
        for build, binary in builds:
            pool.cli = binary
            pool.mount(f'verify-{build}', '--read-only')
            try:
                for kind, bodies in (('hot', hot), ('cold', cold)):
                    for i, body in enumerate(bodies):
                        assert (pool.mnt / f'{kind}-{i}').read_bytes() == body
            finally:
                pool.export()
        print(json.dumps(dict(verified_files=(len(hot) + len(cold)) * len(builds))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 5), default=4)
    parser.add_argument('--candidate', type=Path, help='require mixed byte scan protection on this build')
    parser.add_argument('--unequal-tail', action='store_true',
                        help='compare uniform and unequal resident sizes; require protection on --candidate')
    parser.add_argument('--handoff', action='store_true',
                        help='require an all-hit first reuse pass on --candidate and 15 refills on the baseline')
    args = parser.parse_args()
    if args.handoff and (not args.unequal_tail or args.candidate is None):
        parser.error('--handoff requires --unequal-tail and --candidate')
    assert __debug__ and sys.platform == 'linux' and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds,
        args.candidate.resolve(strict=True) if args.candidate else None, args.unequal_tail, args.handoff)
