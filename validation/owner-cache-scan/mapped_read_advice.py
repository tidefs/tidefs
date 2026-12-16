#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare default and random advice on a fixed mount with warm owner data."""

import argparse
from collections import Counter
from contextlib import ExitStack
import json
import mmap
import os
from pathlib import Path
import random
import re
import tempfile
from time import monotonic_ns

from concurrent_warm import seed, tide_mount
from fixed_page_drop import FILES, sample, scan
from fixed_remount_timing import verify
from warm_timing import END, SEND, WIDTH, capture, trace_events, tracer

PAGE = 4096
ARMS = (('sparse', 'default'), ('sparse', 'random'),
        ('sequential', 'default'), ('sequential', 'random'))


def reads(trace):
    counts = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', trace)
    assert counts and counts[1] == counts[2], 'trace data lost'
    keys = [(connection, unique) for _, connection, unique in SEND.findall(trace)]
    assert len(set(keys)) == len(keys) and len({conn for conn, _ in keys}) <= 1, keys
    pending = set(keys)
    widths = Counter()
    for _, _, event, details in trace_events(trace):
        if event != 'fuse_request_end':
            continue
        conn, unique, length, error = END.fullmatch(details).groups()
        if (conn, unique) in pending:
            pending.remove((conn, unique))
            size = int(length) - 16  # FUSE output header
            assert error == '0' and PAGE <= size <= WIDTH and size % PAGE == 0, (size, error)
            widths[size] += 1
    assert not pending, pending
    return widths


def access(pool, trace, bodies, offsets, advice, drop):
    before_uuid, before_bytes, before = sample(pool)
    with ExitStack() as stack:
        mappings = []
        for i in range(len(bodies)):
            reader = stack.enter_context((pool.mnt / f'entry-{i}').open('rb', buffering=0))
            if drop:
                os.posix_fadvise(reader.fileno(), 0, WIDTH, os.POSIX_FADV_DONTNEED)
            view = stack.enter_context(mmap.mmap(reader.fileno(), WIDTH, access=mmap.ACCESS_READ))
            if advice == 'random':
                view.madvise(mmap.MADV_RANDOM)
            mappings.append(view)
        checked = 0
        with capture(trace):
            start = monotonic_ns()
            for i, pages in enumerate(offsets):
                for offset in pages:
                    assert mappings[i][offset:offset + PAGE] == bodies[i][offset:offset + PAGE], (i, offset)
                    checked += 1
            elapsed = monotonic_ns() - start
    widths = reads((trace / 'trace').read_text())
    after_uuid, after_bytes, after = sample(pool)
    assert (after_uuid, after_bytes) == (before_uuid, before_bytes)
    assert after_bytes >= len(bodies) * WIDTH
    delta = {key: after[key] - before[key] for key in ('hits', 'hit_bytes', 'misses', 'fills', 'refused_fills',
                                                      'evictions', 'invalidations')}
    reply_bytes = sum(width * count for width, count in widths.items())
    assert delta.pop('hits') == sum(widths.values()), (delta, widths)
    assert delta.pop('hit_bytes') == reply_bytes and not any(delta.values()), (delta, widths)
    if drop:
        assert reply_bytes >= checked * PAGE and reply_bytes <= len(bodies) * WIDTH, (checked, widths)
    else:
        assert not widths, widths
    return dict(pages=checked, requested_bytes=checked * PAGE, reply_bytes=reply_bytes,
                reply_widths=dict(sorted(widths.items())), elapsed_ns=elapsed, retained_bytes=after_bytes)


def run(cli, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    assert not list(Path('/sys/fs/fuse/connections').iterdir()), 'expected no other FUSE connections'
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='mapped-read-advice-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            with tide_mount(pool, 'measure', '--read-only') as mounted, tracer(False) as trace:
                # Include any readahead submitted off the faulting thread.
                send = trace / 'events/fuse/fuse_request_send/filter'
                send.write_text('opcode == 15\n')
                assert os.statvfs(mounted).f_flag & os.ST_RDONLY
                assert len(list(Path('/sys/fs/fuse/connections').iterdir())) == 1
                _, _, before = sample(pool)
                for i, body in enumerate(bodies):
                    with (mounted / f'entry-{i}').open('rb', buffering=0) as reader:
                        os.posix_fadvise(reader.fileno(), 0, WIDTH, os.POSIX_FADV_RANDOM)
                        assert os.pread(reader.fileno(), WIDTH, 0) == body
                _, _, after = sample(pool)
                assert after['fills'] - before['fills'] == FILES
                full = tuple(range(0, WIDTH, PAGE))
                for trial in range(rounds):
                    rng = random.Random(trial)
                    sparse = [(rng.choice(full[2:-2]),) for _ in bodies]
                    shift = trial % len(ARMS)
                    for pattern, advice in ARMS[shift:] + ARMS[:shift]:
                        offsets = sparse if pattern == 'sparse' else [full] * len(bodies)
                        cold = access(pool, trace, bodies, offsets, advice, True)
                        warm = access(pool, trace, bodies, offsets, advice, False)
                        print(json.dumps(dict(round=trial, pattern=pattern, advice=advice,
                                              cold=cold, warm=warm)), flush=True)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                verify(mounted, bodies)
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=FILES)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
