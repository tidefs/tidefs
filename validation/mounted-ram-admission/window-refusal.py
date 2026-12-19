#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Separate a local window-extension refusal from a read or credit failure."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
from selectors import DefaultSelector, EVENT_READ
import subprocess
import tempfile

from overlap_fixture import CAP, FIELDS, PAGE, WHOLE, WIDTH, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

COUNTERS = FIELDS + ('window_hits', 'window_fills', 'window_refused_fills',
                     'pressure_deferrals', 'pressure_retry_failures', 'sibling_grants')
LOCAL = 'window_local_room_refusals'


def check_activity(reply, pool, count):
    status = json.loads(reply)
    assert status['pool_name'] == pool.name and status['cache_only'], status
    cache = status['mounted_read_cache']
    assert cache['sampling']['unavailable_mounts'] == 0, cache
    samples = [cache['activity']]
    if not status.get('activity_only'):
        rows = [row['mount_activity'] for row in cache['datasets'] if row['mount_activity'] is not None]
        assert len(rows) == 1, rows
        samples.append(rows[0])
    for stats in samples:
        if count is None:
            assert LOCAL not in stats, stats
        else:
            assert stats[LOCAL] == count, stats
    return status


def activity_views(pool, count, client):
    args = ('pool', 'status', pool.name, '--json')
    for mode in ('--cache-only', '--cache-activity-only'):
        check_activity(pool.ctl(*args, mode), pool, count)
        if client is not None:
            reply = subprocess.check_output([client, *args, mode], env=pool.env, timeout=60)
            check_activity(reply, pool, count)
    with subprocess.Popen([client or pool.cli, *args, '--cache-activity-only', '--watch-ms', '50'],
                          env=pool.env, stdout=subprocess.PIPE) as watch:
        try:
            with DefaultSelector() as selector:
                selector.register(watch.stdout, EVENT_READ)
                assert selector.select(10), 'no live cache watch sample'
                status = check_activity(watch.stdout.readline(), pool, count)
                assert status['activity_only'] and 'cache_watch' in status, status
        finally:
            watch.terminate()
            watch.wait(timeout=10)


def trial(pool, ballast, body, ballast_tail, tight, legacy, client):
    with ExitStack() as stack:
        for name, data in ballast.items():
            with ExitStack() as temporary:
                read(open_reader(temporary, pool, name), data)
        name, data = ballast_tail
        read(open_reader(stack, pool, name), data)
        fd = open_reader(stack, pool, 'edge')
        counts, resident, charge = sample(pool, cache_only=True)
        assert counts.get(LOCAL) == (None if legacy else 0), counts
        counters = COUNTERS if legacy else COUNTERS + (LOCAL,)
        assert resident['whole_files'] == len(ballast) + 1 and resident['windows'] == 0
        assert counts['evictions'] == counts['refused_fills'] == 0

        def step(page, *, hit=False, fill=False, refusal=False):
            nonlocal counts, charge
            offset = page * PAGE
            read(fd, body[offset:offset + WIDTH], offset)
            after, resident, charged = sample(pool, cache_only=True)
            delta = {key: after[key] - counts[key] for key in counters}
            expected = dict.fromkeys(counters, 0)
            expected.update(hits=int(hit), window_hits=int(hit), misses=int(not hit),
                            fills=int(fill), window_fills=int(fill), fill_bytes=int(fill) * WIDTH,
                            refused_fills=int(refusal), window_refused_fills=int(refusal))
            if not legacy:
                expected[LOCAL] = int(refusal)
            assert delta == expected, (page, tight, delta, expected)
            if not fill:
                assert charge == charged, (page, charge, charged)
            counts, charge = after, charged
            return dict(page=page, activity=delta, room=CAP - charge, windows=resident['windows'])

        learn_first = step(16)
        first = step(16, fill=True)
        room = first['room']
        assert (room < WIDTH) == tight and first['windows'] == 1, first
        steps = [learn_first, first, step(20), step(20, refusal=tight, fill=not tight)]
        if tight:
            steps.extend([step(20, refusal=True), step(21), step(21, refusal=True)])
        else:
            steps.append(step(20, hit=True))
        steps.append(step(16, hit=True))
        assert steps[-1]['windows'] == (1 if tight else 2), steps
        count = None if legacy else 3 * int(tight)
        activity_views(pool, count, client)
        return dict(tight=tight, headroom=room, steps=steps)


def run(cli, scratch, reverse, legacy, client):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    rng = random.Random(217)
    ballast = {f'whole-{i}': rng.randbytes(WHOLE) for i in range(127)}
    tails = {f'tail-{size}': rng.randbytes(size << 10) for size in (96, 104)}
    body = rng.randbytes(256 << 10)
    files = ballast | tails | {'edge': body}
    with tempfile.TemporaryDirectory(prefix='window-refusal-', dir=scratch) as root:
        pool = Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-refusal', '--options', 'noatime')
            seed_files(pool, files)
            pool.export()
            for tight, name in zip((reverse, not reverse), sorted(tails, key=lambda n: len(tails[n]), reverse=reverse), strict=True):
                pool.mount(name, '--options', 'noatime')
                print(json.dumps(trial(pool, ballast, body, (name, tails[name]), tight, legacy, client)), flush=True)
                pool.export()
            pool.mount('verify-refusal', '--read-only')
            for name, data in files.items():
                assert (pool.mnt / name).read_bytes() == data, name
            pool.export()
            print(json.dumps(dict(verified_files=len(files))), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reverse', action='store_true')
    parser.add_argument('--legacy-owner', action='store_true', help='expect the counter to be absent')
    parser.add_argument('--status-cli', type=Path, help='cross-check with a separate status client')
    args = parser.parse_args()
    assert __debug__
    client = args.status_cli.resolve(strict=True) if args.status_cli else None
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reverse, args.legacy_owner, client)
