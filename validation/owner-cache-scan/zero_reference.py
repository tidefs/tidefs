#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare zero-file return behavior on fresh read-only mounts, without timing."""

import argparse
from contextlib import contextmanager, ExitStack
import errno
import json
import mmap
import os
from pathlib import Path
from random import Random
import subprocess as sp
from tempfile import TemporaryDirectory

from rotated import (FilePageResidency, ceph_config, load, reference, scan,
                     tidefs_mount, zfs_mount)

sparse = load('sparse_whole_file', Path(__file__).resolve().parents[1] /
              'mounted-ram-admission' / 'sparse-whole-file.py')
CARRIERS = ('tidefs-before', 'tidefs-compact', 'openzfs', 'ceph-fuse-200m',
            'ceph-fuse-16m', 'ceph-kernel')
KINDS = (*sparse.KINDS, 'late-nonzero')
WIDTH = sparse.WHOLE
PAGE = sparse.PAGE
CONTROL = 'mapped-control'
CONTROL_BYTES = b'\xf1' * WIDTH
ARC_GAUGES = ('size', 'c', 'c_min', 'c_max')


def emit(**row):
    print(json.dumps(row), flush=True)


def seek_data(fd):
    try:
        return sparse.first_data(fd)
    except OSError as error:
        if error.errno not in (errno.EINVAL, errno.EOPNOTSUPP, errno.ENOSYS):
            raise
        return 'unsupported'


def tide_stats(pool):
    activity, residency, charge = sparse.sample(pool)
    return {key: activity[key] for key in sparse.FIELDS}, {
        'charge': charge, 'whole_files': residency['whole_files'],
        'payload_bytes': residency['whole_file_bytes'], 'table_bytes': residency['table_bytes'],
        'zero_files': residency.get('zero_files', 0),
        'zero_bytes': residency.get('zero_file_logical_bytes', 0),
    }


def arc_stats():
    stats = scan.arc_stats()
    gauges = {key: stats.pop(key) for key in ARC_GAUGES}
    return stats, gauges


def check_observer(probe, root):
    # Fault a separate file after sampling workload counters.
    with (root / CONTROL).open('rb', buffering=0) as reader:
        assert os.fstat(reader.fileno()).st_uid == os.geteuid()
        before = probe.count(reader)
        with mmap.mmap(reader.fileno(), WIDTH, access=mmap.ACCESS_READ) as mapped:
            assert mapped[:] == CONTROL_BYTES
        after = probe.count(reader)
        assert (before, after) == (0, probe.pages), (reader.name, before, after)
        os.posix_fadvise(reader.fileno(), 0, WIDTH, os.POSIX_FADV_DONTNEED)
        return [before, after, probe.count(reader)]


def measure(root, anchors, arrivals, advice, stats, tidefs):
    assert os.statvfs(root).f_flag & os.ST_RDONLY, root
    probe = FilePageResidency()
    phases = {}
    with ExitStack() as stack:
        files = anchors | arrivals
        readers = {name: stack.enter_context((root / name).open('rb', buffering=0)) for name in files}
        for reader in readers.values():
            st = os.fstat(reader.fileno())
            assert (st.st_size, st.st_uid) == (WIDTH, os.geteuid()), (reader.name, st)
            if advice == 'discard':
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        initial, initial_gauges = stats()
        if tidefs:
            assert not any(initial.values()) and not any(initial_gauges.values()), initial_gauges

        def sweep(label, sequence):
            nonlocal initial
            pages_before, pages_after = 0, 0
            for name in sequence:
                reader = readers[name]
                fd = reader.fileno()
                if advice == 'discard':
                    os.posix_fadvise(fd, 0, WIDTH, os.POSIX_FADV_DONTNEED)
                pages = probe.count(reader)
                if advice == 'discard':
                    assert not pages, (root, label, name, pages)
                pages_before += pages
                assert os.pread(fd, WIDTH, 0) == files[name], (root, label, name)
                pages_after += probe.count(reader)
            after, gauges = stats()
            delta = {key: after[key] - initial[key] for key in after}
            assert all(value >= 0 for value in delta.values()), (root, label, delta)
            if tidefs:
                probes = delta['hits'] + delta['misses']
                if advice == 'discard':
                    assert probes == len(sequence), (label, probes, len(sequence))
                assert delta['miss_requested_bytes'] == WIDTH * delta['misses'], (label, delta)
            phases[label] = dict(reads=len(sequence), pages_before=pages_before, pages_after=pages_after,
                                 counters=delta, gauges=gauges)
            initial = after

        for i in range(1, 4):
            sweep(f'prime-{i}', anchors)
        for i in range(1, 4):
            sweep(f'arrival-{i}', arrivals)
        returned = list(anchors)
        Random(94).shuffle(returned)
        sweep('anchor-return', returned)
        sweep('arrival-return', arrivals)
        layout = []
        for name, body in arrivals.items():
            fd = readers[name].fileno()
            layout.append(dict(st_blocks=os.fstat(fd).st_blocks, seek_data=seek_data(fd)))
            assert os.pread(fd, PAGE, WIDTH - 7) == body[-7:], (root, name, 'short read')
            assert os.pread(fd, 1, WIDTH) == b'', (root, name, 'EOF')
    return dict(phases=phases, layout=layout, mapped_control_pages=check_observer(probe, root),
                short_reads=len(arrivals), eof_reads=len(arrivals))


def seed(root, anchors, arrivals):
    root.mkdir()
    sparse.write_files(root, anchors | {CONTROL: CONTROL_BYTES}, arrivals)


def run(before, compact, runtime):
    scan.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and scan.WIDTH == WIDTH
    assert not scan.zpool('list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    scan.configure('one')
    anchors, arrivals = sparse.dense_anchors(), sparse.arrival_files(KINDS)
    with TemporaryDirectory(prefix='zero-reference-', dir=runtime) as scratch, ExitStack() as cleanup:
        work = Path(scratch)
        pool = scan.Pool(before, work / 'tidefs', b'x')
        cleanup.callback(pool.close)
        pool.seed()
        with tidefs_mount(pool, 'zero-seed') as root:
            seed(root / 'zero', anchors, arrivals)
        seal = sparse.member_digest(pool)
        zfs_dir, ceph_point = work / 'zfs', work / 'ceph'
        zfs_dir.mkdir()
        ceph_point.mkdir()
        with reference.reference(zfs_dir) as (zfs, member, zfs_point):
            seed(zfs_point / 'zero', anchors, arrivals)
            emit(openzfs_properties=sp.check_output([
                'zfs', 'get', '-Hp', '-o', 'property,value',
                'recordsize,compression,primarycache,secondarycache,atime,checksum', zfs
            ], text=True, timeout=12).splitlines())
        with reference.ceph_mount(runtime, ceph_point, kernel=False, writable=True) as root:
            seed(root / 'zero', anchors, arrivals)

        @contextmanager
        def mount(carrier, tag):
            if carrier.startswith('tidefs-'):
                pool.cli = before if carrier == 'tidefs-before' else compact
                with tidefs_mount(pool, tag, read_only=True) as root:
                    yield root, lambda: tide_stats(pool), {}
                assert sparse.member_digest(pool) == seal, tag
            elif carrier == 'openzfs':
                with zfs_mount(zfs, member, zfs_point, read_only=True) as root:
                    yield root, arc_stats, {}
            else:
                kernel = carrier == 'ceph-kernel'
                target = (16 << 20) if carrier == 'ceph-fuse-16m' else None
                with reference.ceph_mount(runtime, ceph_point, kernel=kernel,
                                          object_cache_bytes=target) as root:
                    if kernel:
                        # No comparable per-client objecter counter in this carrier.
                        yield root, lambda: ({}, {}), {}
                    else:
                        socket = runtime / 'client.bench.asok'
                        assert socket.is_socket(), socket
                        size = ceph_config(socket)
                        assert size == (target if target is not None else 200 << 20), size
                        yield root, lambda: (scan.ceph_stats(socket), {}), {'client_oc_size': size}

        for reverse in (False, True):
            order = CARRIERS[::-1] if reverse else CARRIERS
            kinds = KINDS[::-1] if reverse else KINDS
            arms = ('keep', 'discard') if reverse else ('discard', 'keep')
            for kind in kinds:
                for advice in arms:
                    for carrier in order:
                        tag = f'{int(reverse)}-{kind}-{advice}-{carrier}'
                        with mount(carrier, tag) as (root, stats, extra):
                            result = measure(root / 'zero', anchors, arrivals[kind], advice,
                                             stats, carrier.startswith('tidefs-'))
                        emit(reverse=reverse, carrier=carrier, kind=kind, advice=advice,
                             **extra, **result)
            files = anchors | {CONTROL: CONTROL_BYTES}
            for group in arrivals.values():
                files.update(group)
            for carrier in order:
                with mount(carrier, f'{int(reverse)}-verify-{carrier}') as (root, _, _):
                    for name, body in files.items():
                        assert (root / 'zero' / name).read_bytes() == body, (carrier, name)
                emit(reverse=reverse, carrier=carrier, verified_files=len(files))
    assert not scan.zpool('list', '-H', '-o', 'name')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('before', type=Path)
    parser.add_argument('compact', type=Path)
    parser.add_argument('ceph_runtime', type=Path)
    args = parser.parse_args()
    assert __debug__ and not args.before.samefile(args.compact)
    run(args.before.resolve(strict=True), args.compact.resolve(strict=True),
        args.ceph_runtime.resolve(strict=True))
