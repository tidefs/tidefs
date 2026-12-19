#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare backing reads and admission after refreshing a packed cache entry."""

import argparse
from contextlib import ExitStack
import ctypes
import errno
import json
import os
from pathlib import Path
from random import Random
import subprocess
from tempfile import TemporaryDirectory

from overlap_fixture import BackingReads, PAGE, WHOLE, open_reader, read, sample, seed_files
from run import Pool, configure, require_private_runtime

BODY = 64 << 10
WINDOWS = ((0, PAGE), *((BODY * i, BODY) for i in range(1, 16, 2)))
WINDOW_BYTES = sum(width for _, width in WINDOWS)
PATCH_OFFSET = 3 * BODY + 13
PATCH = b'new bytes'
PUNCHES = {
    'body': (PATCH_OFFSET, len(PATCH)),
    'header-edge': (PAGE - 5, PAGE + 12),
    'gap': (2 * PAGE, PAGE),
    'wide': (0, 4 * PAGE + 1),
}
FIELDS = ('hits', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes', 'evictions',
          'evicted_bytes', 'scan_bypasses', 'scan_bypassed_fill_bytes', 'window_trims',
          'window_trim_bytes', 'sibling_grants')


def punch(fd, offset, width):
    fallocate = ctypes.CDLL(None, use_errno=True).fallocate
    fallocate.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
    if fallocate(fd, 0x03, offset, width) != 0:  # KEEP_SIZE | PUNCH_HOLE
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def arm(pool, files, anchors, arrivals, args, legacy, label):
    pool.mount(label, '--options', 'noatime')
    body = files['hot']
    reads = 0

    def sweep(names):
        nonlocal reads
        for name in names:
            data = body if name == 'hot' else files[name]
            ranges = WINDOWS if name == 'hot' else ((0, len(data)),)
            with ExitStack() as stack:
                fd = open_reader(stack, pool, name)
                for start, width in ranges:
                    read(fd, data[start:start + width], start)
                    reads += 1

    phases = ('overwrite-return', 'arrival-1', 'arrival-2', 'arrival-3',
              'anchor-return', 'entrant-return', 'final-window-return')
    io = BackingReads(pool, args.backing, *phases)
    rows = {}

    def check_phase(phase, names):
        before, _, _ = sample(pool)
        start = io.start(phase)
        sweep(names)
        traffic = io.finish(start)
        after, resident, charge = sample(pool)
        counters = {field: after[field] - before[field] for field in FIELDS}
        expected = sum(len(WINDOWS) if name == 'hot' else 1 for name in names)
        assert counters['hits'] + counters['misses'] == expected, (phase, counters)
        assert counters['sibling_grants'] == 0, (phase, counters)
        assert traffic['resident_member_pages_before_pass'] == (
            0 if args.backing == 'ext4-cold' else pool.member.stat().st_size // os.sysconf('SC_PAGE_SIZE'))
        rows[phase] = dict(activity=counters, residency=resident, charge=charge, backing=traffic)

    path = pool.mnt / 'hot'
    with path.open('r+b', buffering=0) as writer:
        for _ in range(3):
            sweep(['hot'])
        for _ in range(3):
            sweep(anchors)
        before, resident, charged = sample(pool)
        assert resident['cluster_entries'] == 1 and resident['windows'] == len(WINDOWS), resident
        assert resident['window_bytes'] == WINDOW_BYTES, resident
        assert resident['whole_files'] == len(anchors), resident
        assert resident['two_chance_bytes'] == resident['whole_file_bytes'] + WINDOW_BYTES, resident
        headroom = (16 << 20) - charged
        if len(anchors) == 123:
            assert 0 < headroom < WHOLE, (headroom, resident)
        else:
            assert headroom > len(arrivals) * WHOLE, (headroom, resident)

        if args.punch:
            start, width = PUNCHES[args.punch]
            with path.open('rb', buffering=0) as reader:
                try:
                    punch(reader.fileno(), start, width)
                except OSError as error:
                    assert error.errno == errno.EBADF, error
                else:
                    raise AssertionError('read-only punch succeeded')
            unchanged, still_resident, still_charged = sample(pool)
            assert still_charged == charged and still_resident == resident
            assert unchanged['invalidated_bytes'] == before['invalidated_bytes']
            assert unchanged['window_refresh_bytes'] == before['window_refresh_bytes']
            punch(writer.fileno(), start, width)
            replacement = bytes(width)
            kept = not legacy and args.punch != 'wide'
            copied = sum(max(0, min(start + width, offset + n) - max(start, offset))
                         for offset, n in WINDOWS) if kept else 0
        else:
            start, replacement = PATCH_OFFSET, PATCH
            assert os.pwrite(writer.fileno(), PATCH, start) == len(PATCH)
            kept = not legacy
            copied = len(PATCH) if kept else 0
        os.fsync(writer.fileno())
        body = body[:start] + replacement + body[start + len(replacement):]
        after, resident, charge = sample(pool)
        assert (charge == charged if kept else charge <= charged - WINDOW_BYTES), (charged, charge, resident)
        assert resident['windows'] == (len(WINDOWS) if kept else 0), resident
        assert after['window_refresh_bytes'] - before['window_refresh_bytes'] == copied, after
        if args.punch:
            assert after['invalidated_bytes'] - before['invalidated_bytes'] == (0 if kept else WINDOW_BYTES + 8)

        if not args.arrivals_first:
            check_phase('overwrite-return', ['hot'])
            returned = rows['overwrite-return']['activity']
            assert returned['misses'] == (0 if kept else len(WINDOWS)), returned
            assert returned['miss_requested_bytes'] == (0 if kept else WINDOW_BYTES), returned
        for phase in phases[1:4]:
            check_phase(phase, arrivals)
        anchor_order = anchors.copy()
        Random(94).shuffle(anchor_order)
        check_phase('anchor-return', anchor_order)
        check_phase('entrant-return', arrivals)
        check_phase('final-window-return', ['hot'])
        assert os.pread(writer.fileno(), PAGE, len(body)) == b''
    pool.export()
    pool.mount('reimport-' + label, '--read-only')
    assert os.statvfs(path).f_flag & os.ST_RDONLY and path.read_bytes() == body
    for name in anchors + arrivals:
        assert (pool.mnt / name).read_bytes() == files[name], name
    pool.export()
    print(json.dumps(dict(legacy=legacy, backing=args.backing, layout=len(anchors), headroom=headroom,
                          after_write_charge=charge, arrivals_first=args.arrivals_first,
                          candidate_first=args.candidate_first,
                          punch=args.punch, bytes_refreshed=copied,
                          mounted_reads=reads, eof_checks=1,
                          read_only_files=1 + len(anchors) + len(arrivals), phases=rows)), flush=True)


def run(args):
    require_private_runtime()
    configure('one')
    rng = Random(1589)
    anchors = [f'anchor-{i:03d}' for i in range(args.anchors)]
    arrivals = [f'entrant-{i}' for i in range(4)]
    files = {name: rng.randbytes(WHOLE) for name in anchors + arrivals}
    files['hot'] = rng.randbytes(2 << 20)
    builds = [(args.baseline, True), (args.candidate, False)]
    if args.candidate_first:
        builds.reverse()
    with TemporaryDirectory(prefix='header-body-backing-', dir=args.scratch) as root, ExitStack() as cleanup:
        pool = Pool(args.baseline, Path(root) / 'pool', b's')
        cleanup.callback(pool.close)
        pool.seed()
        pool.mount('seed-files', '--options', 'noatime')
        seed_files(pool, files)
        pool.export()
        # Both owners import the same offline bytes, including commit and allocator state.
        seed = Path(root) / 'member.seed'
        pool.member.rename(seed)
        for cli, legacy in builds:
            label = 'before' if legacy else 'after'
            pool.cli = cli
            subprocess.run(['cp', '--reflink=auto', '--sparse=always', seed, pool.member],
                           check=True, timeout=120)
            arm(pool, files, anchors, arrivals, args, legacy, label)
            pool.member.unlink()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path, help='private directory on the guest ext4 backing filesystem')
    parser.add_argument('--anchors', type=int, choices=(119, 123), required=True)
    parser.add_argument('--backing', choices=('ext4-cold', 'ext4-warm'), required=True)
    parser.add_argument('--arrivals-first', action='store_true',
                        help='skip the immediate hot return and contend before any post-commit reuse')
    parser.add_argument('--candidate-first', action='store_true')
    parser.add_argument('--punch', choices=PUNCHES, help='test hole punch instead of overwrite')
    run(parser.parse_args())
