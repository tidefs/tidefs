#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check warm owner hits during synced overwrites on a sibling mount."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from subprocess import run
import tempfile
from threading import Barrier
from time import monotonic_ns

from concurrent_warm import cpu_steal, seed
from run import mounted
from sibling_scan import HOT, WIDTH, LIMITS, ROLES, mounts, status
from simultaneous import overlap
from warm_timing import read_pass, scan, summary


PASSES = 6
OFFSET = 1023
COUNTERS = ('hits', 'hit_bytes', 'misses', 'fills', 'fill_bytes', 'evictions', 'invalidations',
            'file_refreshes', 'file_refresh_bytes', 'sibling_grants', 'sibling_evictions')


def follow(previous, current):
    assert previous['dataset_id'] == current['dataset_id'], (previous, current)
    delta = {k: current['mount_activity'][k] - previous['mount_activity'][k] for k in COUNTERS}
    assert min(delta.values()) >= 0, delta
    return delta


def check_charge(pool, rows, uncharged=None):
    assert pool['retained_bytes'] == sum(row['retained_bytes'] for row in rows.values()), pool
    for role, row in rows.items():
        if role == uncharged:
            assert row['retained_bytes'] == 0 and 'mount_residency' not in row, row
            continue
        resident = row['mount_residency']
        assert resident['whole_files'] == HOT and resident['whole_file_bytes'] == HOT * WIDTH, row
        assert resident['windows'] == resident['window_bytes'] == 0, row
        assert row['retained_bytes'] == resident['whole_file_bytes'] + resident['table_bytes'], row
        assert LIMITS[1] - WIDTH < row['retained_bytes'] <= LIMITS[1], row
    limit = LIMITS[0] if uncharged is None else LIMITS[1]
    headroom = 2 * WIDTH if uncharged is None else WIDTH
    assert limit - headroom < pool['retained_bytes'] <= limit, pool


def verify_delta(before, after, reader, writer, refresh):
    old_pool, old_rows = before
    new_pool, new_rows = after
    assert old_pool['import_id'] == new_pool['import_id'], (old_pool, new_pool)
    check_charge(old_pool, old_rows)
    check_charge(new_pool, new_rows, None if refresh else writer)
    assert old_rows[reader]['retained_bytes'] == new_rows[reader]['retained_bytes']
    assert old_rows[reader]['mount_residency'] == new_rows[reader]['mount_residency']
    if refresh:
        assert old_rows[writer]['retained_bytes'] == new_rows[writer]['retained_bytes']
    counts = [follow(old_rows[i], new_rows[i]) for i in range(2)]
    want = dict.fromkeys(COUNTERS, 0)
    assert counts[reader] == (want | dict(hits=HOT * PASSES, hit_bytes=HOT * PASSES * WIDTH)), counts
    writes = dict(file_refreshes=HOT, file_refresh_bytes=8 * HOT) if refresh else dict(invalidations=HOT)
    assert counts[writer] == (want | writes), counts
    assert all(new_pool['activity'][k] - old_pool['activity'][k] == sum(row[k] for row in counts)
               for k in COUNTERS), counts
    return counts


def measure(pool, child, bodies, trial, writer, child_refresh):
    reader = 1 - writer
    refresh = writer == 0 or child_refresh
    order = random.Random(420 + trial).sample(range(HOT), HOT)
    updated = bodies[writer].copy()
    patches = {i: (1 + trial * HOT + i).to_bytes(8, 'little') for i in order}
    with mounts(pool, child, f'write-{trial}') as roots, ExitStack() as stack:
        paths = [[root / f'entry-{i}' for i in range(HOT)] for root in roots]
        fds = [[stack.enter_context(path.open('rb', buffering=0)).fileno() for path in group] for group in paths]
        for group in fds:
            for fd in group:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for group, want in zip(fds, bodies, strict=True):
            read_pass(group, want, order * 3)
        writes = [stack.enter_context(path.open('r+b', buffering=0)).fileno() for path in paths[writer]]
        before = status(pool)
        check_charge(*before)
        start = Barrier(2, timeout=10)

        def overwrite():
            intervals = []
            start.wait()
            for i in order:
                patch = patches[i]
                data = updated[i]
                assert data[OFFSET:OFFSET+len(patch)] != patch, i
                tick = monotonic_ns()
                assert os.pwrite(writes[i], patch, OFFSET) == len(patch), i
                os.fsync(writes[i])
                intervals.append((tick, monotonic_ns()))
                updated[i] = data[:OFFSET] + patch + data[OFFSET+len(patch):]
            return intervals

        with ThreadPoolExecutor(max_workers=1) as tasks:
            peer = tasks.submit(overwrite)
            stolen, ticks = cpu_steal()['cpu']
            start.wait()
            reads = read_pass(fds[reader], bodies[reader], order * PASSES)
            synced = peer.result(timeout=90)
        overlap_reads = len(overlap(reads, synced))
        overlap_writes = len(overlap(synced, reads))
        assert min(overlap_reads, overlap_writes) >= 16, (overlap_reads, overlap_writes)
        after = status(pool, include_uncharged=True)
        counts = verify_delta(before, after, reader, writer, refresh)
        # Reread through already-open descriptors. A refresh must hit the
        # updated copy; an invalidation must miss and refill with new data.
        after_reads = read_pass(fds[writer], updated, order)
        final_stolen, final_ticks = cpu_steal()['cpu']
        reread = status(pool)
        check_charge(*reread)
        assert reread[0]['import_id'] == after[0]['import_id']
        assert reread[0]['retained_bytes'] == before[0]['retained_bytes']
        expected = dict.fromkeys(COUNTERS, 0)
        result = dict(hits=HOT, hit_bytes=HOT * WIDTH) if refresh else dict(misses=HOT, fills=HOT, fill_bytes=HOT * WIDTH)
        observed = follow(after[1][writer], reread[1][writer])
        assert observed == expected | result, observed
        assert follow(after[1][reader], reread[1][reader]) == expected
        assert all(reread[0]['activity'][k] - after[0]['activity'][k] == observed[k] for k in COUNTERS)
        result = dict(trial=trial, writer=ROLES[writer], reader=ROLES[reader], overlap_reads=overlap_reads,
                      overlap_writes=overlap_writes, retained_bytes=after[0]['retained_bytes'], counts=counts,
                      reread_hits=observed['hits'], reread_fills=observed['fills'],
                      foreground=summary(end - start for start, end in reads),
                      synced_write=summary(end - start for start, end in synced),
                      writer_reread=summary(end - start for start, end in after_reads),
                      guest_steal_ticks=final_stolen - stolen, guest_cpu_ticks=final_ticks - ticks)
    bodies[writer] = updated
    return result


def main(cli, scratch, rounds, reverse, child_refresh):
    scan.require_private_runtime()
    scan.configure('one')
    bodies = [[scan.data(mount * HOT + i) for i in range(HOT)] for mount in range(2)]
    with tempfile.TemporaryDirectory(prefix='sibling-write-cache-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = scan.Pool(cli, work / 'pool', b's')
        child = work / 'child'
        child.mkdir()

        def detach():
            if mounted(child):
                run(['umount', '--lazy', '--no-canonicalize', child], check=True, timeout=10)

        stack.callback(pool.close)
        stack.callback(detach)
        pool.seed()
        pool.mount('create-child')
        pool.ctl('dataset', 'create', 'filesystem', pool.name + '/child', '--no-mount')
        pool.export()
        with mounts(pool, child, 'seed-both') as roots:
            for path, want in zip(roots, bodies, strict=True):
                seed(path, want)
        for trial in range(rounds):
            print(json.dumps(measure(pool, child, bodies, trial, (trial + reverse) % 2, child_refresh)), flush=True)
        with mounts(pool, child, 'verify', ro=True) as roots:
            for path, want in zip(roots, bodies, strict=True):
                for i, body in enumerate(want):
                    assert (path / f'entry-{i}').read_bytes() == body, (path, i)
    print(json.dumps(dict(verified_files=2 * HOT, rounds=rounds)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', choices=(1, 2, 4), type=int, default=2)
    parser.add_argument('--reverse', action='store_true')
    parser.add_argument('--expect-child-refresh', action='store_true',
                        help='require in-place refresh on the child as well as root')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.reverse,
         args.expect_child_refresh)
