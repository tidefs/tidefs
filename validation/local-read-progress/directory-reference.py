#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare names-only and attribute listings on matched read-only mounts."""

import argparse
from collections import Counter
from contextlib import contextmanager, ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import stat
import statistics
import subprocess
import tempfile
import time

spec = importlib.util.spec_from_file_location('reference', Path(__file__).with_name('fixed-ceph-reference.py'))
reference = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reference)
workload = reference.workload
TRACE = Path('/sys/kernel/tracing/instances')
ENTRIES = 1024


def seed(root, expected):
    path = root / 'listing'
    path.mkdir()
    root_fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        for name, (mode, size) in expected.items():
            fd = os.open(name, os.O_CREAT | os.O_WRONLY | os.O_EXCL | os.O_CLOEXEC,
                         mode, dir_fd=root_fd)
            try:
                os.fchmod(fd, mode)
                os.ftruncate(fd, size)
            finally:
                os.close(fd)
        os.fsync(root_fd)
    finally:
        os.close(root_fd)


def export_zfs(name):
    # A just-closed listing can still leave the disposable mount busy.
    # Retry only that refusal; preserve all other export errors.
    deadline = time.monotonic() + 15
    while True:
        result = subprocess.run(['zpool', 'export', name], text=True, capture_output=True, timeout=30)
        if result.returncode == 0:
            return
        if f"cannot export '{name}': pool is busy" not in result.stderr or time.monotonic() >= deadline:
            raise RuntimeError(result.stderr.strip())
        time.sleep(.1)


@contextmanager
def opened_zfs(work, expected):
    name = 'qdir' + os.urandom(4).hex()
    path, member = work / 'zfs', work / 'zfs-member'
    path.mkdir()
    with member.open('xb') as f:
        f.truncate(2 << 30)
    command = workload.command
    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', path,
            '-O', 'atime=off', '-O', 'compression=off', name, member)
    try:
        seed(path, expected)
    finally:
        export_zfs(name)

    @contextmanager
    def mount(_):
        command('zpool', 'import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', name)
        try:
            yield path
        finally:
            export_zfs(name)

    yield mount


def listing(path, attrs):
    if not attrs:
        return os.listdir(path)
    with os.scandir(path) as iterator:
        rows = []
        for entry in iterator:
            st = entry.stat(follow_symlinks=False)
            rows.append((entry.name, st.st_mode, st.st_size, st.st_nlink))
        return rows


def check(rows, expected, attrs):
    assert len(rows) == len(expected), len(rows)
    if not attrs:
        assert set(rows) == set(expected)
        return
    actual = {name: (stat.S_IMODE(mode), size) for name, mode, size, links in rows
              if stat.S_ISREG(mode) and links == 1}
    assert actual == expected, (len(actual), len(expected))


def measure(path, expected, attrs, passes):
    assert os.statvfs(path).f_flag & os.ST_RDONLY
    samples = []
    for _ in range(passes + 1):
        start = time.monotonic_ns()
        rows = listing(path, attrs)
        samples.append(time.monotonic_ns() - start)
        check(rows, expected, attrs)
        # Do not include freeing the previous result in the next timed listing.
        del rows
    warm = sorted(samples[1:])
    return dict(first_ns=samples[0], p50_ns=statistics.median(warm),
                p95_ns=warm[(95 * passes - 1) // 100], warm_total_ns=sum(warm))


@contextmanager
def trace_instance():
    instance = TRACE / f'tidefs-directory-reference-{os.getpid()}'
    instance.mkdir()
    try:
        (instance / 'tracing_on').write_text('0')
        event = instance / 'events/fuse/fuse_request_send'
        (event / 'filter').write_text(f'common_pid == {os.getpid()}')
        (event / 'enable').write_text('1')
        yield instance
    finally:
        instance.rmdir()


def trace_listing(instance, path, expected, attrs):
    check(listing(path, attrs), expected, attrs)
    trace = instance / 'trace'
    control = instance / 'tracing_on'
    trace.write_text('')
    control.write_text('1')
    try:
        rows = listing(path, attrs)
    finally:
        control.write_text('0')
    check(rows, expected, attrs)
    raw = trace.read_text()
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    assert sizes and sizes[1] == sizes[2], raw[:1024]
    counts = Counter(re.findall(r'fuse_request_send: connection \d+ req \d+ opcode \d+ \((FUSE_\w+)\)', raw))
    assert sum(counts.values()) == int(sizes[1]), counts
    assert counts['FUSE_OPENDIR'] == 1, counts
    return dict(sorted(counts.items()))


def main(args):
    workload.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    print(json.dumps(dict(kernel=os.uname().release, zfs=workload.command('zfs', 'version'),
                          ceph=workload.command('ceph', '--version'))), flush=True)
    workload.configure('one')
    expected = {f'entry-{i:05d}-' + 'x' * 84: (0o640 | ((i % 2) << 2), 17 + (i % 31) * 128)
                for i in range(ENTRIES)}
    with tempfile.TemporaryDirectory(prefix='directory-reference-', dir=args.runtime) as scratch, ExitStack() as stack:
        work = Path(scratch)
        pool = workload.Pool(args.tidefs, work / 'tidefs', b's')
        stack.callback(pool.close)
        with pool.member.open('xb') as member:
            member.truncate(2 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        pool.mount('populate', '--options', 'noatime')
        seed(pool.mnt, expected)
        pool.export()

        @contextmanager
        def mounted_tide(phase, strict):
            opts = ('--coherency', 'strict') if strict else ()
            pool.mount(phase, '--read-only', '--options', 'noatime', *opts)
            try:
                assert pool.status()['mounted_cache_host_admission'] == 'reserved'
                yield pool.mnt
            finally:
                pool.export()

        ceph = work / 'ceph'
        ceph.mkdir()
        with reference.ceph_mount(args.runtime, ceph, kernel=False, writable=True) as root:
            seed(root, expected)
        carriers = {
            'tidefs-buffered': lambda phase: mounted_tide(phase, False),
            'tidefs-strict': lambda phase: mounted_tide(phase, True),
            'openzfs': stack.enter_context(opened_zfs(work, expected)),
            'ceph-kernel': lambda _: reference.ceph_mount(args.runtime, ceph, kernel=True),
            'ceph-fuse': lambda _: reference.ceph_mount(args.runtime, ceph, kernel=False),
        }
        for seq in range(args.rounds):
            order = list(carriers)
            random.Random(801 + seq).shuffle(order)
            for label in order:
                for attrs in ((False, True) if seq % 2 == 0 else (True, False)):
                    mode = 'attrs' if attrs else 'names'
                    with carriers[label](f'{seq}-{label}-{mode}') as mount:
                        result = measure(mount / 'listing', expected, attrs, args.passes)
                    print(json.dumps(dict(kind='timing', carrier=label, round=seq, mode=mode,
                                          entries=ENTRIES, warm_lists=args.passes, **result)), flush=True)
        if args.trace:
            with trace_instance() as trace:
                for label in ('tidefs-buffered', 'tidefs-strict', 'ceph-fuse'):
                    for attrs in (False, True):
                        mode = 'attrs' if attrs else 'names'
                        with carriers[label](f'trace-{label}-{mode}') as mount:
                            counts = trace_listing(trace, mount / 'listing', expected, attrs)
                        print(json.dumps(dict(kind='trace', carrier=label, mode=mode, requests=counts)), flush=True)
    assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'reference remains imported'


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('runtime', type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 9), required=True)
    p.add_argument('--passes', type=int, choices=range(1, 17), default=8)
    p.add_argument('--trace', action='store_true')
    args = p.parse_args()
    for name in ('tidefs', 'runtime'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    assert __debug__
    main(args)
