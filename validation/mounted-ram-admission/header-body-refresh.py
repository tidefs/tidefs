#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check local FUSE overwrite refresh of a cached header plus packed windows."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
from random import Random
from tempfile import TemporaryDirectory

from overlap_fixture import PAGE, WIDTH, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

RANGES = ((0, PAGE), *((WIDTH * i, WIDTH) for i in range(1, 16, 2)))
PAYLOAD = sum(n for _, n in RANGES)
CASES = {
    'sync': (0, 0, 0, True),
    'disjoint': (256 * PAGE, 5 * PAGE, 0, True),
    'header': (19, 7, 7, True),
    'body': (3 * WIDTH + 13, 9, 9, True),
    'cross-gap': (PAGE - 5, PAGE + 12, 12, True),
    'wide-overlap': (0, 4 * PAGE + 1, 0, False),
    'append': (0, 7, 0, False),
    'truncate': (0, 7, 0, False),
}


def arm(pool, original, case, legacy, reverse):
    label = ('before-' if legacy else 'after-') + case
    pool.mount('measure-' + label, '--options', 'noatime')
    path = pool.mnt / 'hot'
    ranges = RANGES[::-1] if reverse else RANGES
    body = original
    mounted_reads = 0

    def sweep():
        nonlocal mounted_reads
        with ExitStack() as stack:
            fd = open_reader(stack, pool, 'hot')
            for start, n in ranges:
                read(fd, body[start:start + n], start)
                mounted_reads += 1

    with path.open('r+b', buffering=0) as writer:
        for _ in range(3):
            sweep()
        before, residency, charge = sample(pool)
        assert residency['cluster_entries'] == 1 and residency['windows'] == len(ranges), residency
        assert residency['window_bytes'] == PAYLOAD and residency['large_windows'] == len(ranges) - 1, residency
        sweep()
        primed, now, charged = sample(pool)
        assert charged == charge and now == residency, now
        assert primed['hits'] - before['hits'] == len(ranges) and primed['misses'] == before['misses']

        start, n, copied, keep = CASES[case]
        if case == 'append':
            start = len(body)
        if case == 'truncate':
            os.ftruncate(writer.fileno(), len(body) - n)
            body = body[:-n]
        elif n:
            payload = Random(8399).randbytes(n)
            assert os.pwrite(writer.fileno(), payload, start) == n
            body = body[:start] + payload + body[start + n:]
        os.fsync(writer.fileno())
        mutated, now, charged = sample(pool)
        kept = case == 'sync' or (keep and not legacy)
        assert charged == (charge if kept else 0), (case, now, charged, charge)
        if kept:
            assert now == residency, (case, now, residency)
        assert mutated['window_refreshes'] - primed['window_refreshes'] == int(copied > 0 and not legacy), mutated
        assert mutated['window_refresh_bytes'] - primed['window_refresh_bytes'] == (0 if legacy else copied), mutated

        sweep()
        after, now, _ = sample(pool)
        expected = dict(hits=len(ranges) if kept else 0, misses=0 if kept else len(ranges),
                        miss_requested_bytes=0 if kept else PAYLOAD, fills=0, evictions=0, sibling_grants=0)
        for key, value in expected.items():
            assert after[key] - mutated[key] == value, (case, key, after, mutated, now)
        # Check the data outside cached coverage and the exact new EOF.
        with ExitStack() as stack:
            fd = open_reader(stack, pool, 'hot')
            if n and case != 'truncate':
                read(fd, body[start:start + n], start)
                mounted_reads += 1
            assert os.fstat(fd).st_size == len(body)
            assert os.pread(fd, PAGE, len(body)) == b''
    pool.export()
    pool.mount('reimport-' + label, '--read-only')
    assert os.statvfs(path).f_flag & os.ST_RDONLY and path.read_bytes() == body
    pool.export()
    print(json.dumps(dict(case=case, legacy=legacy, reverse=reverse, primed_charge=charge,
                          after_write_charge=charged, copied=0 if legacy else copied,
                          post_write=expected, mounted_reads=mounted_reads, read_only_files=1)), flush=True)


def main(args):
    require_private_runtime()
    configure('one')
    builds = [(args.candidate, False)]
    if args.baseline:
        builds.insert(0, (args.baseline, True))
    if args.candidate_first:
        builds.reverse()
    with TemporaryDirectory(prefix='header-body-refresh-', dir=args.scratch) as root, ExitStack() as cleanup:
        pool = Pool(builds[0][0], Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        pool.seed()
        original = Random(841).randbytes(2 << 20)
        for case in args.cases:
            for cli, legacy in builds:
                pool.cli = cli
                pool.mount(('seed-before-' if legacy else 'seed-after-') + case, '--options', 'noatime')
                path = pool.mnt / 'hot'
                path.unlink(missing_ok=True)
                seed_files(pool, {'hot': original})
                pool.export()
                arm(pool, original, case, legacy, args.reverse)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--reverse', action='store_true', help='read body windows in descending order, then header')
    parser.add_argument('--candidate-first', action='store_true')
    parser.add_argument('--cases', nargs='+', choices=CASES, default=list(CASES))
    main(parser.parse_args())
