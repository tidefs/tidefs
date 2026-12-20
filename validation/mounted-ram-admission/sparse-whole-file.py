#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure whole-file residency for holes, written zeros and nonzero data."""

import argparse
from contextlib import ExitStack
import ctypes
import errno
from hashlib import file_digest
import json
import os
from pathlib import Path
from random import Random
import subprocess as sp
from tempfile import TemporaryDirectory

from overlap_fixture import PAGE, WHOLE, open_reader, read, sample
from run import Pool, configure, require_private_runtime

KINDS = ('hole', 'written-zero', 'dense')
ARRIVALS = 16
ZERO = bytes(WHOLE)
FIELDS = ('hits', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes',
          'evictions', 'evicted_bytes', 'scan_bypasses', 'sibling_grants')


def first_data(fd):
    try:
        return os.lseek(fd, 0, os.SEEK_DATA)
    except OSError as error:
        if error.errno != errno.ENXIO:
            raise
        return None


def seed(pool, anchors, arrivals):
    pool.seed()
    pool.mount('seed-files', '--options', 'noatime')
    for name, body in anchors.items():
        with (pool.mnt / name).open('xb') as f:
            assert f.write(body) == len(body)
    for kind, group in arrivals.items():
        for name, body in group.items():
            with (pool.mnt / name).open('xb') as f:
                if kind == 'hole':
                    f.truncate(len(body))
                else:
                    assert f.write(body) == len(body)
    sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
    pool.export()


def member_digest(pool):
    with pool.member.open('rb') as member:
        return file_digest(member, 'sha256').hexdigest()


def arm(pool, anchor_count, anchors, group, kind, reverse, build, *, continuation=None):
    label = f'{anchor_count}-{kind}-{build}'
    pool.mount(label, '--read-only', '--options', 'noatime')
    selected = dict(list(anchors.items())[:anchor_count])
    files = selected | group | (continuation or {})
    rows = {}
    with ExitStack() as stack:
        fds = {name: open_reader(stack, pool, name) for name in files}
        layout = {'first_data': [first_data(fds[name]) for name in group],
                  'st_blocks': [os.fstat(fds[name]).st_blocks for name in group]}
        assert all(os.fstat(fd).st_size == len(files[name]) for name, fd in fds.items())
        # Keep the origin of the bytes separate from Linux's sparse seek view.
        if kind in ('hole', 'dense'):
            assert all(offset == (None if kind == 'hole' else 0)
                       for offset in layout['first_data']), (kind, layout)
        before, _, charge = sample(pool)
        assert charge == 0, charge

        def sweep(label, sequence):
            nonlocal before
            for name in sequence:
                read(fds[name], files[name])
            after, resident, charge = sample(pool)
            delta = {key: after[key] - before[key] for key in FIELDS}
            assert delta['hits'] + delta['misses'] == len(sequence), (label, delta)
            widths = {len(files[name]) for name in sequence}
            assert len(widths) == 1 and delta['miss_requested_bytes'] == delta['misses'] * widths.pop(), (label, delta)
            assert delta['sibling_grants'] == 0 and resident['windows'] == 0, (label, delta, resident)
            rows[label] = dict(reads=len(sequence), activity=delta, charge=charge,
                               whole_files=resident['whole_files'], payload_bytes=resident['whole_file_bytes'],
                               zero_files=resident.get('zero_files', 0),
                               zero_bytes=resident.get('zero_file_logical_bytes', 0),
                               table_bytes=resident['table_bytes'], two_chance_bytes=resident['two_chance_bytes'])
            before = after
            return resident

        for i in range(3):
            primed = sweep(f'prime-{i+1}', selected)
        assert primed['whole_files'] == anchor_count
        assert primed['two_chance_bytes'] == sum(map(len, selected.values()))
        for i in range(3):
            arrived = sweep(f'arrival-{i+1}', group)
            if anchor_count == 256 and i == 0:
                assert arrived['whole_files'] == 256 and not arrived.get('zero_files', 0)
        if continuation:
            sweep('dense-continuation-1', continuation)
            sweep('dense-continuation-2', continuation)
        anchor_return = list(selected)
        Random(94).shuffle(anchor_return)
        sweep('anchor-return', anchor_return)
        sweep('arrival-return', group)
        if build != 'single':
            for name in group:
                fd = fds[name]
                end = len(group[name])
                os.posix_fadvise(fd, end - PAGE, PAGE, os.POSIX_FADV_DONTNEED)
                assert os.pread(fd, PAGE, end - 7) == group[name][-7:]
        assert all(os.pread(fds[name], 1, len(body)) == b'' for name, body in group.items())
    pool.export()
    pool.mount(f'verify-{label}', '--read-only', '--options', 'noatime')
    for name, body in files.items():
        assert (pool.mnt / name).read_bytes() == body, name
    pool.export()
    return dict(build=build, anchors=anchor_count, kind=kind, reverse=reverse, layout=layout, phases=rows,
                eof_checks=len(group), partial_checks=len(group) if build != 'single' else 0,
                verified_files=len(files))


def coherence(pool, build):
    pool.mount(f'coherence-{build}', '--options', 'noatime')
    expected = {}
    for what in ('overwrite', 'truncate', 'punch'):
        name = f'hole-{len(expected)}'
        path = pool.mnt / name
        before, _, _ = sample(pool)
        with path.open('r+b', buffering=0) as writer, ExitStack() as stack:
            fd = open_reader(stack, pool, name)
            read(fd, ZERO)
            read(fd, ZERO)
            warm, resident, _ = sample(pool)
            assert (warm['misses'] - before['misses'], warm['hits'] - before['hits']) == (1, 1)
            assert resident.get('zero_files', 0) >= int(build == 'candidate')
            if what == 'overwrite':
                assert os.pwrite(writer.fileno(), b'X', WHOLE - 1) == 1
                out = ZERO[:-1] + b'X'
            elif what == 'truncate':
                writer.truncate(PAGE)
                out = ZERO[:PAGE]
            else:
                fallocate = ctypes.CDLL(None, use_errno=True).fallocate
                fallocate.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
                assert fallocate(writer.fileno(), 0x03, PAGE, PAGE) == 0, ctypes.get_errno()
                out = ZERO
            os.fsync(writer.fileno())
            after, now, _ = sample(pool)
            if build == 'candidate':
                assert now['zero_files'] == resident['zero_files'] - 1, (what, now, resident)
                assert after['invalidations'] == warm['invalidations'] + 1
                assert after['invalidated_bytes'] == warm['invalidated_bytes']
            read(fd, out)
            assert os.pread(fd, 1, len(out)) == b''
            expected[name] = out
    pool.export()
    pool.mount(f'verify-coherence-{build}', '--read-only', '--options', 'noatime')
    for name, body in expected.items():
        assert (pool.mnt / name).read_bytes() == body, name
    pool.export()
    return dict(build=build, coherence=list(expected), exact_reads=9, eof_checks=3, verified_files=3)


def payload(kind, index):
    if kind == 'dense':
        return bytes([index + 129]) * WHOLE
    if kind == 'late-nonzero':
        return ZERO[:-1] + bytes([index + 1])
    return ZERO


def main(args):
    require_private_runtime()
    configure('one')
    anchors = {f'anchor-{i}': bytes([i+1]) * WHOLE for i in range(127)}
    kinds = (*KINDS, 'late-nonzero') if args.candidate else KINDS
    arrivals = {kind: {f'{kind}-{i}': payload(kind, i) for i in range(ARRIVALS)} for kind in kinds}
    builds = [('before', args.cli), ('candidate', args.candidate)] if args.candidate else [('single', args.cli)]
    if args.candidate_first:
        builds.reverse()
    with TemporaryDirectory(prefix='sparse-whole-file-', dir=args.scratch) as root:
        slot_anchors = {f'slot-{i}': bytes([i % 255 + 1]) * (4 * PAGE) for i in range(256)}
        slot_group = {f'slot-hole-{i}': bytes(4 * PAGE) for i in range(ARRIVALS)}
        pool = Pool(args.cli, Path(root) / 'pool', b's')
        try:
            seed_anchors = anchors | slot_anchors if args.candidate else anchors
            seed_arrivals = arrivals | {'hole': arrivals['hole'] | slot_group} if args.candidate else arrivals
            seed(pool, seed_anchors, seed_arrivals)
            sealed = member_digest(pool)
            sizes = (127, 63) if args.reverse else (63, 127)
            order = kinds[::-1] if args.reverse else kinds
            for n in sizes:
                for kind in order:
                    for build, cli in builds:
                        pool.cli = cli
                        result = arm(pool, n, anchors, arrivals[kind], kind, args.reverse, build)
                        assert member_digest(pool) == sealed
                        print(json.dumps(result), flush=True)
            if args.candidate:
                for build, cli in builds:
                    pool.cli = cli
                    result = arm(pool, 256, slot_anchors, slot_group, 'hole', args.reverse, build)
                    assert member_digest(pool) == sealed
                    print(json.dumps(result), flush=True)
                    result = arm(pool, 127, anchors, arrivals['hole'], 'hole-then-dense',
                                 args.reverse, build, continuation=arrivals['dense'])
                    assert member_digest(pool) == sealed
                    print(json.dumps(result), flush=True)
                seed_member = Path(root) / 'seed.member'
                pool.member.rename(seed_member)
                for build, cli in builds:
                    pool.cli = cli
                    sp.run(['cp', '--reflink=auto', '--sparse=always', seed_member, pool.member],
                           check=True, timeout=60)
                    assert member_digest(pool) == sealed
                    print(json.dumps(coherence(pool, build)), flush=True)
                    pool.member.unlink()
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda name: Path(name).resolve(strict=True))
    parser.add_argument('scratch', type=lambda name: Path(name).resolve(strict=True))
    parser.add_argument('--reverse', action='store_true', help='reverse the size and arrival order')
    parser.add_argument('--candidate', type=lambda name: Path(name).resolve(strict=True))
    parser.add_argument('--candidate-first', action='store_true')
    args = parser.parse_args()
    if args.candidate_first and args.candidate is None:
        parser.error('--candidate-first requires --candidate')
    assert __debug__
    main(args)
