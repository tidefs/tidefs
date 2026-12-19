#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check repeated overlapping interior reads against the local byte budget."""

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

COUNTERS = FIELDS + ('window_fills', 'invalidations', 'sibling_grants', 'miss_requested_bytes')


def trial(pool, files, tail, first, second, backing, compete):
    body = files['edge']
    ballast = [name for name in files if name.startswith('whole-')] + [tail]
    result = {}
    with ExitStack() as stack:
        names = [*ballast, 'edge', 'scan'] + (['newcomer'] if compete else [])
        fds = {name: open_reader(stack, pool, name) for name in names}
        io = BackingReads(pool, backing, 'reuse', 'arrival', 'return-1', 'return-2') if backing else None

        def whole(name):
            read(fds[name], files[name])

        def window(which, page, pages=2):
            offset = page * PAGE
            read(fds[which], files[which][offset:offset + pages * PAGE], offset)

        def step(label, action, *, may_evict=False):
            before, _, previous = sample(pool, cache_only=True)
            start = io.start(label) if io else None
            action()
            reads = io.finish(start) if io else {}
            after, resident, charge = sample(pool, cache_only=True)
            result[label] = {key: after[key] - before[key] for key in COUNTERS} | {
                'bytes_before': previous, 'bytes': charge, 'window_bytes': resident['window_bytes']} | reads
            assert result[label]['sibling_grants'] == 0, (label, result[label])
            if not may_evict:
                assert result[label]['evictions'] == 0, (label, result[label])
            return result[label]

        for name in ballast:
            whole(name)
        stats, resident, _ = sample(pool, cache_only=True)
        assert resident['windows'] == 0 and resident['whole_files'] == len(ballast)
        assert stats['evictions'] == stats['refused_fills'] == 0
        for i, page in enumerate((first, first, second, second)):
            row = step(f'learn-{i}', lambda: window('edge', page))
            assert (row['misses'], row['miss_requested_bytes'], row['fills']) == (1, WIDTH, i % 2), row
        before_merge = result['learn-1']
        room = CAP - before_merge['bytes']
        assert before_merge['window_bytes'] == WIDTH and 0 <= room < WIDTH, (tail, result)
        assert (room >= PAGE) == (tail == 'tail-100'), room
        if backing:
            step('reuse', lambda: [window('edge', p) for p in (first, second) * 6])
        else:
            for i in range(12):
                step(f'reuse-{i}', lambda: window('edge', (first, second)[i % 2]))
        one_pass = step('one-pass', lambda: [window('scan', p) for p in range(4, 16)])
        assert (one_pass['misses'], one_pass['fills']) == (12, 0), one_pass
        returned = step('return-ballast', lambda: [whole(n) for n in ballast])
        assert (returned['hits'], returned['misses']) == (len(ballast), 0), returned
        if compete:
            arrival = step('arrival', lambda: whole('newcomer'), may_evict=True)
            assert (arrival['misses'], arrival['miss_requested_bytes']) == (1, PAGE), arrival
            # Keep polling and the next backing preparation outside each pass.
            # Return the original whole-file set in insertion order, then the
            # newcomer and both edge windows. Repeat without resetting the owner.
            def return_set():
                for name in (*ballast, 'newcomer'):
                    whole(name)
                window('edge', first)
                window('edge', second)

            for turn in (1, 2):
                step(f'return-{turn}', return_set, may_evict=True)

        def overwrite():
            patch = b'Z' * PAGE
            offset = max(first, second) * PAGE
            with (pool.mnt / 'edge').open('r+b', buffering=0) as writer:
                assert os.pwrite(writer.fileno(), patch, offset) == len(patch)
                os.fsync(writer.fileno())
            files['edge'] = body[:offset] + patch + body[offset + PAGE:]

        updated = step('overwrite', overwrite)
        assert updated['window_bytes'] == 0, updated
        step('read-after-write', lambda: window('edge', min(first, second), 3))
        end = (max(first, second) + 1) * PAGE

        def truncate():
            with (pool.mnt / 'edge').open('r+b', buffering=0) as writer:
                os.ftruncate(writer.fileno(), end)
                os.fsync(writer.fileno())
            files['edge'] = files['edge'][:end]

        step('truncate', truncate)
        short = files['edge'][max(first, second) * PAGE:]
        os.posix_fadvise(fds['edge'], max(first, second) * PAGE, WIDTH, os.POSIX_FADV_DONTNEED)
        assert os.pread(fds['edge'], WIDTH, max(first, second) * PAGE) == short
    return dict(room=room, steps=result)


def run(stock, candidate, scratch, reverse, pilot, backing, cases):
    require_private_runtime()
    if backing:
        fs = subprocess.check_output(['findmnt', '-T', scratch, '-n', '-o', 'FSTYPE'], text=True).strip()
        assert fs == 'ext4', fs
    configure('one')
    rng = random.Random(217)
    files = {f'whole-{i}': rng.randbytes(WHOLE) for i in range(127)}
    files |= {'tail-100': rng.randbytes(100 << 10), 'tail-104': rng.randbytes(104 << 10),
              'edge': rng.randbytes(256 << 10), 'scan': rng.randbytes(256 << 10)}
    variants = {'higher': ('tail-100', 16, 17), 'lower': ('tail-100', 17, 16),
                'tight': ('tail-104', 16, 17), 'compete': ('tail-100', 16, 17)}
    if 'compete' in cases:
        files['newcomer'] = rng.randbytes(PAGE)
    with tempfile.TemporaryDirectory(prefix='shared-window-page-', dir=scratch) as root:
        pool = Pool(stock, Path(root) / 'pool', b's')
        try:
            pool.seed()
            pool.mount('seed-shared-window', '--options', 'noatime')
            seed_files(pool, files)
            pool.export()
            ordered = list(enumerate(cases))
            for i, name in ordered[::-1] if reverse else ordered:
                tail, first, second = variants[name]
                builds = [('stock', stock)] + ([] if pilot else [('candidate', candidate)])
                for label, binary in builds[::-1] if bool(i % 2) != reverse else builds:
                    pool.cli = binary
                    pool.mount(f'{name}-{label}', '--options', 'noatime')
                    state = files.copy()
                    result = trial(pool, state, tail, first, second, backing, name == 'compete')
                    pool.export()
                    pool.mount(f'verify-{name}-{label}', '--read-only')
                    for file, body in state.items():
                        assert (pool.mnt / file).read_bytes() == body, file
                    pool.export()
                    print(json.dumps(dict(build=label, case=name, backing=backing,
                                          verified_files=len(state)) | result), flush=True)
                    if pilot:
                        return
                    pool.mount(f'restore-{name}-{label}', '--options', 'noatime')
                    assert (pool.mnt / 'edge').write_bytes(files['edge']) == len(files['edge'])
                    pool.export()
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stock', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reverse', action='store_true')
    parser.add_argument('--pilot', action='store_true')
    parser.add_argument('--backing', choices=('ext4-cold', 'ext4-warm'))
    parser.add_argument('--cases', nargs='+', choices=('higher', 'lower', 'tight', 'compete'),
                        default=('higher', 'lower', 'tight'))
    args = parser.parse_args()
    assert __debug__
    run(args.stock.resolve(strict=True), args.candidate.resolve(strict=not args.pilot),
        args.scratch.resolve(strict=True), args.reverse, args.pilot, args.backing, args.cases)
