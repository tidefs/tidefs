#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check whether a second window can reuse one cold copy at the dataset limit."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import subprocess
import tempfile

from overlap_fixture import BackingReads, CAP, FIELDS, PAGE, WHOLE, WIDTH, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

COUNTERS = FIELDS + ('window_hits', 'window_fills', 'window_local_room_refusals', 'sibling_grants')
ORDERS = ('clock', 'reverse', 'shuffle-19', 'shuffle-71', 'ballast-first')


def trial(pool, files, order, backing):
    donor = 'head-8'
    ballast = [name for name in files if name.startswith('whole-')] + ['tail-96']
    with ExitStack() as stack:
        fds = {name: open_reader(stack, pool, name) for name in (donor, 'edge', 'scan', *ballast)}

        def whole(name):
            read(fds[name], files[name])

        whole(donor)
        for name in ballast:
            whole(name)
        counts, resident, charge = sample(pool, cache_only=True)
        assert resident['whole_files'] == len(ballast) + 1 and resident['windows'] == 0
        assert counts['evictions'] == counts['refused_fills'] == 0
        steps = {}
        first = 'return-ballast' if order == 'ballast-first' else 'return-head'
        io = BackingReads(pool, backing, first, 'second-return') if backing else None

        def step(label, request):
            nonlocal counts, charge
            start = io.start(label) if io else None
            request()
            reads = io.finish(start) if io else {}
            after, resident, charged = sample(pool, cache_only=True)
            steps[label] = {key: after[key] - counts[key] for key in COUNTERS} | {
                'charge_before': charge, 'charge': charged, 'windows': resident['windows']} | reads
            assert steps[label]['sibling_grants'] == 0
            counts, charge = after, charged
            return steps[label]

        def window(which, page):
            offset = page * PAGE
            read(fds[which], files[which][offset:offset+WIDTH], offset)

        for i, page in enumerate((16, 16, 20, 20)):
            step(f'learn-{i}', lambda: window('edge', page))
        for k in ('learn-0', 'learn-2'):
            row = steps[k]
            assert row['misses'] == 1 and row['fills'] == row['evictions'] == 0, (order, k, row)
        assert steps['learn-1']['windows'] == 1 and 0 <= CAP - steps['learn-1']['charge'] < WIDTH, steps
        assert steps['learn-3']['charge'] == steps['learn-3']['charge_before'], steps
        for i in range(8):
            step(f'reuse-{i}', lambda: window('edge', (16,20)[i % 2]))
        one_pass = step('one-pass', lambda: [window('scan', p) for p in range(4,28,2)])
        assert one_pass['misses'] == 12 and one_pass['fills'] == one_pass['evictions'] == 0, one_pass
        reread = list(ballast)
        if order == 'reverse':
            reread.reverse()
        if order.startswith('shuffle-'):
            random.Random(int(order.split('-')[1])).shuffle(reread)
        if order == 'ballast-first':
            step('return-ballast', lambda: [whole(n) for n in reread])
            step('return-head', lambda: whole(donor))
        else:
            step('return-head', lambda: whole(donor))
            step('return-ballast', lambda: [whole(n) for n in reread])
        for i in range(4):
            step(f'after-return-{i}', lambda: window('edge', (16,20)[i % 2]))
        # Revisit the original set once more in the same order, but duplicate
        # no read within a pass. Track subsequent misses rather than assuming
        # that a single favorable return order restores the old residency.
        first = [donor, *reread] if order != 'ballast-first' else [*reread, donor]
        step('second-return', lambda: [whole(n) for n in first])
        for i in range(4):
            step(f'after-second-{i}', lambda: window('edge', (16,20)[i % 2]))
        return steps


def run(stock, candidate, scratch, reverse, orders, backing):
    require_private_runtime()
    if backing:
        filesystem = subprocess.check_output(['findmnt', '-T', scratch, '-n', '-o', 'FSTYPE'], text=True).strip()
        assert filesystem == ('tmpfs' if backing == 'tmpfs' else 'ext4'), (backing, filesystem)
    configure('one')
    rng = random.Random(217)
    files = {f'whole-{i}': rng.randbytes(WHOLE) for i in range(127)}
    for name, length in (('head-4', 4), ('head-8', 8), ('tail-96', 96), ('tail-100', 100),
                         ('edge', 256), ('scan', 256)):
        files[name] = rng.randbytes(length << 10)
    with tempfile.TemporaryDirectory(prefix='window-return-order-', dir=scratch) as root:
        pool = Pool(stock, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-donor', '--options', 'noatime')
            seed_files(pool, files)
            pool.export()
            for i, order in enumerate(orders[::-1] if reverse else orders):
                builds = [('stock', stock)] + [('candidate', candidate)]
                for name, binary in builds[::-1] if bool(i % 2) != reverse else builds:
                    pool.cli = binary
                    pool.mount(f'{name}-{order}', '--options', 'noatime')
                    result = trial(pool, files, order, backing)
                    row = dict(build=name, order=order, steps=result)
                    if backing:
                        row['backing'] = backing
                    print(json.dumps(row), flush=True)
                    pool.export()
            pool.mount('verify-donor', '--read-only')
            for name, data in files.items():
                assert (pool.mnt / name).read_bytes() == data, name
            pool.export()
            print(json.dumps(dict(verified_files=len(files))), flush=True)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stock', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reverse', action='store_true')
    parser.add_argument('--orders', choices=ORDERS, nargs='+', default=ORDERS)
    parser.add_argument('--backing', choices=('tmpfs', 'ext4-warm', 'ext4-cold'))
    args = parser.parse_args()
    assert __debug__
    run(args.stock.resolve(strict=True), args.candidate.resolve(strict=True),
        args.scratch.resolve(strict=True), args.reverse, args.orders, args.backing)
