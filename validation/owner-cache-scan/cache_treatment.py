#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a reserved and bypassed mounted cache with and without page-drop advice."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import tempfile

from warm_timing import (HOT, MAX_SCAN, WIDTH, capture, fuse_intervals, read_pass,
                         sample, scan, summary, tracer)

ARMS = (('reserved', True, 'original'), ('bypassed', True, 'original'),
        ('bypassed', False, 'original'), ('reserved', False, 'original'))
POST_SCAN_ARMS = (('reserved', False, 'original'), ('reserved', False, 'tail'),
                  ('reserved', True, 'original'), ('reserved', True, 'tail'))
COUNTERS = ('hits', 'hit_bytes', 'misses', 'fills', 'scan_bypasses', 'evictions', 'hit_probe_ns', 'recycled_fills')


def delta(before, after):
    final, _ = after
    start, _ = before
    result = {k: final.get(k, 0) - start.get(k, 0) for k in COUNTERS}
    result.update({k: final[k] - start[k] for k in final if k.startswith('diagnostic_')})
    assert all(v >= 0 for v in result.values()), result
    return result


def verify_charge(status, admission):
    assert status['mounted_cache_host_admission'] == admission, status
    cache = status['mounted_read_cache']
    assert cache['limit_bytes'] == (32 << 20 if admission == 'reserved' else 0), cache
    assert cache['retained_bytes'] == 0, cache


def measure(pool, path, round_index, admission, drop_pages, target, post_scan_drop):
    root = pool.mnt / 'scan'
    expected = [scan.data(i) for i in range(HOT + MAX_SCAN)]
    hot = list(range(HOT))
    random.Random(420).shuffle(hot)
    target_indices = hot if target == 'original' else [n + MAX_SCAN for n in hot]
    return_drops = drop_pages or post_scan_drop
    with ExitStack() as stack:
        fds = [stack.enter_context((root / f'entry-{i}').open('rb', buffering=0)).fileno()
               for i in range(len(expected))]
        for fd in fds:
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        initial = sample(pool)
        for _ in range(3):
            read_pass(fds, expected, hot, drop_pages=drop_pages)
        warmed = sample(pool)
        scan_times = read_pass(fds, expected, range(HOT, HOT + MAX_SCAN), drop_pages=drop_pages)
        scanned = sample(pool)
        with capture(path):
            app = read_pass(fds, expected, target_indices, drop_pages=return_drops)
        followed = sample(pool)
        trace = (path / 'trace').read_text()
        pairs = fuse_intervals(trace, app, allow_page_hits=not return_drops)
        messages = sum(pair is not None for pair in pairs)
        repeated = None
        if post_scan_drop:
            with capture(path):
                repeat_app = read_pass(fds, expected, target_indices, drop_pages=True)
            repeat_pairs = fuse_intervals((path / 'trace').read_text(), repeat_app)
            after_repeat = sample(pool)
            counts = delta(followed, after_repeat)
            assert counts['hits'] + counts['misses'] == len(repeat_pairs) == HOT, counts
            assert counts['hit_bytes'] == counts['hits'] * WIDTH, counts
            repeated = dict(activity=counts, retained_bytes=after_repeat[1], fuse_reads=len(repeat_pairs),
                            application=summary(end - start for start, end in repeat_app),
                            fuse=summary(end - start for start, end, _ in repeat_pairs))
    warming = delta(initial, warmed)
    scanning = delta(warmed, scanned)
    returning = delta(scanned, followed)
    assert 0 <= returning['hits'] <= messages <= HOT, (messages, returning)
    charge = warmed[1]
    if admission == 'reserved':
        assert 0 < charge <= 16 << 20 and all(0 <= row[1] <= 16 << 20
                                              for row in (scanned, followed)), (warmed, scanned, followed)
        assert returning['hits'] + returning['misses'] == messages, (messages, returning)
        assert returning['hit_bytes'] == returning['hits'] * WIDTH, returning
        if drop_pages:
            assert charge == scanned[1] == followed[1], (warmed, scanned, followed)
            assert (scanning['hits'], scanning['misses'], scanning['scan_bypasses'],
                    scanning['fills'], scanning['evictions']) == (0, MAX_SCAN, MAX_SCAN, 0, 0), scanning
            if target == 'original':
                assert returning['hits'] == messages, (messages, returning)
                assert not any(returning[k] for k in ('fills', 'evictions')), returning
    else:
        assert initial[1] == charge == scanned[1] == followed[1] == 0
        assert not any(row[k] for row in (warming, scanning, returning)
                       for k in ('hits', 'fills', 'hit_bytes', 'evictions'))
    if return_drops:
        assert messages == HOT, (messages, returning)
    row = dict(round=round_index, admission=admission, drop_pages=drop_pages, reads=HOT,
               retained_bytes=dict(warmed=charge, scanned=scanned[1], returned=followed[1]),
               fuse_reads=messages, warming=warming, scan=scanning, returning=returning,
               scan_application=summary(end - start for start, end in scan_times),
               application=summary(end - start for start, end in app))
    if repeated is not None:
        row.update(target=target, repeat=repeated)
    if messages:
        row['fuse'] = summary(pair[1] - pair[0] for pair in pairs if pair is not None)
    return row


def run(cli, scratch, rounds, post_scan_drop, baseline):
    scan.require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    policy = scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='owner-treatment-', dir=scratch) as work, ExitStack() as stack:
        pool = scan.Pool(cli, Path(work) / 'pool', b'x')
        stack.callback(pool.close)
        path = stack.enter_context(tracer(False))
        with pool.member.open('xb') as f:
            f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('seed', '--options', 'noatime')
        scan.seed(pool.mnt / 'scan')
        pool.export()
        arms = POST_SCAN_ARMS if post_scan_drop else ARMS
        variants = (('control', baseline), ('candidate', cli)) if baseline else (('candidate', cli),)
        for round_index in range(rounds):
            shift = round_index % len(arms)
            for arm in arms[shift:] + arms[:shift]:
                admission, drop_pages, target = arm
                # Update only our private policy, with the old Pool exported.
                (policy / 'limit').write_text('1\n' if admission == 'reserved' else '0\n')
                # Use the stable arm index, not its shifted position, so
                # each workload runs in both binary orders across rounds.
                order = variants if (round_index + arms.index(arm)) % 2 == 0 else variants[::-1]
                for name, binary in order:
                    pool.cli = binary
                    pool.mount(f'round-{round_index}-{admission}-{int(drop_pages)}-{target}-{name}',
                               '--options', 'noatime')
                    try:
                        verify_charge(pool.status(), admission)
                        row = measure(pool, path, round_index, admission, drop_pages, target, post_scan_drop)
                        print(json.dumps(dict(build=name, **row)), flush=True)
                    finally:
                        pool.export()
        pool.cli = cli
        pool.mount('verify', '--read-only')
        try:
            for i in range(HOT + MAX_SCAN):
                assert (pool.mnt / 'scan' / f'entry-{i}').read_bytes() == scan.data(i), i
        finally:
            pool.export()
    print(json.dumps(dict(verified_files=HOT + MAX_SCAN)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    parser.add_argument('--post-scan-drop', action='store_true',
                        help='compare returns to the original files and scan tail after dropping Linux pages')
    parser.add_argument('--baseline', type=Path, help='alternate a second TideFS binary on the same Pool')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds,
        args.post_scan_drop, args.baseline.resolve(strict=True) if args.baseline else None)
