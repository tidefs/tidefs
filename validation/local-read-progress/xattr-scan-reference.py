#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare exact extended-attribute reads before and after a scan."""

import argparse
from contextlib import contextmanager, ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import statistics
import tempfile
import time

spec = importlib.util.spec_from_file_location('reference', Path(__file__).with_name('fixed-ceph-reference.py'))
reference = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reference)
workload = reference.workload

HOT = 32
COLD = 192
KEY = 'user.probe'
ARC_KEYS = ('demand_metadata_hits', 'demand_metadata_misses', 'demand_metadata_iohits')


def expected(index):
    return bytes([index]) * 128


def seed(mount):
    root = mount / 'attrs'
    root.mkdir()
    random_values = random.Random(427)
    for i in range(HOT + COLD):
        path = root / str(i)
        path.touch(exist_ok=False)
        os.setxattr(path, KEY, expected(i), flags=os.XATTR_CREATE)
        for k in ('user.body0', 'user.body1'):
            os.setxattr(path, k, random_values.randbytes(16 << 10), flags=os.XATTR_CREATE)
    workload.command('sync', '-f', root)


def read_arc():
    rows = (line.split() for line in Path('/proc/spl/kstat/zfs/arcstats').read_text().splitlines())
    values = {row[0]: int(row[2]) for row in rows if row and row[0] in ARC_KEYS}
    assert values.keys() == set(ARC_KEYS), values
    return values, {}


def tide_stats(pool, admitted):
    status = pool.status()
    assert status['mounted_cache_host_admission'] == ('reserved' if admitted else 'bypassed'), status
    report = status['mounted_inode_cache']
    gauges = dict(retained_bytes=report['retained_bytes'], dataset_limit_bytes=report['dataset_limit_bytes'])
    assert gauges['dataset_limit_bytes'] == (4 << 20 if admitted else 0), report
    assert sum(report['allocation_maps'].values()) == 0, report
    assert gauges['retained_bytes'] <= gauges['dataset_limit_bytes'], report
    return report['activity'], gauges


def measure(mount, scan, seq, stats):
    assert os.statvfs(mount).f_flag & os.ST_RDONLY
    root = mount / 'attrs'
    files = [(root / str(i), expected(i)) for i in range(HOT + COLD)]
    hot, cold = list(range(HOT)), list(range(HOT, HOT + COLD))
    random.Random(428 + seq).shuffle(hot)

    def phase(indices):
        begin, _ = stats()
        times = []
        batch_start = time.perf_counter_ns()
        for i in indices:
            path, want = files[i]
            start = time.perf_counter_ns()
            got = os.getxattr(path, KEY)
            times.append(time.perf_counter_ns() - start)
            assert got == want, (i, got)
        elapsed_ns = time.perf_counter_ns() - batch_start
        end, gauges = stats()
        delta = {key: value - begin[key] for key, value in end.items()}
        assert all(value >= 0 for value in delta.values()), (begin, end)
        times.sort()
        return dict(requests=len(times), elapsed_ns=elapsed_ns, p50_ns=statistics.median(times),
                    p95_ns=times[(95 * len(times) - 1) // 100], counters=delta, **gauges)

    phases = {name: phase(hot) for name in ('fill', 'warm-1', 'warm-2')}
    if scan:
        phases['scan'] = phase(cold)
    phases['return'] = phase(hot)
    phases['rewarm'] = phase(hot)
    return phases


@contextmanager
def opened_zfs(work):
    name = 'qxattr' + os.urandom(4).hex()
    path, member = work / 'zfs', work / 'zfs-member'
    path.mkdir()
    with member.open('xb') as f:
        f.truncate(512 << 20)
    command = workload.command
    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', path,
            '-O', 'atime=off', '-O', 'compression=off', '-O', 'xattr=sa', name, member)
    try:
        seed(path)
    finally:
        command('zpool', 'export', name)

    @contextmanager
    def mount(_):
        command('zpool', 'import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', name)
        try:
            yield path
        finally:
            command('zpool', 'export', name)

    yield mount


def main(args):
    workload.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert 1 <= args.rounds <= 8 and os.sysconf('SC_PAGE_SIZE') == workload.PAGE
    assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    print(json.dumps(dict(kernel=os.uname().release, zfs=workload.command('zfs', 'version'),
                          ceph=workload.command('ceph', '--version'))), flush=True)
    policy = workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='xattr-scan-', dir=args.runtime) as scratch, ExitStack() as stack:
        work = Path(scratch)
        pool = workload.Pool(args.tidefs, work / 'tidefs', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        seed(pool.mnt)
        pool.export()

        @contextmanager
        def mounted_tide(phase, admitted):
            (policy / 'limit').write_text('1\n' if admitted else '0\n')
            pool.mount(phase, '--read-only', '--options', 'noatime')
            try:
                yield pool.mnt
            finally:
                pool.export()

        ceph = work / 'ceph'
        ceph.mkdir()
        with reference.ceph_mount(args.runtime, ceph, kernel=False, writable=True) as root:
            seed(root)
        carriers = {
            'tidefs-admitted': (lambda phase: mounted_tide(phase, True), lambda: tide_stats(pool, True)),
            'tidefs-bypassed': (lambda phase: mounted_tide(phase, False), lambda: tide_stats(pool, False)),
            'openzfs': (stack.enter_context(opened_zfs(work)), read_arc),
            'ceph-kernel': (lambda _: reference.ceph_mount(args.runtime, ceph, kernel=True), lambda: ({}, {})),
            'ceph-fuse': (lambda _: reference.ceph_mount(args.runtime, ceph, kernel=False), lambda: ({}, {})),
        }
        labels = list(carriers)
        for seq in range(args.rounds):
            for scan in ((False, True) if seq % 2 == 0 else (True, False)):
                start = (seq + int(scan)) % len(labels)
                for label in labels[start:] + labels[:start]:
                    mount, stats = carriers[label]
                    with mount(f'{seq}-{scan}-{label}') as root:
                        phases = measure(root, scan, seq, stats)
                    if label == "tidefs-admitted":
                        warm = phases["warm-2"]["counters"]
                        assert warm["hits"] == HOT and warm["misses"] == 0, phases
                        if scan:
                            pressure = phases["scan"]
                            assert pressure["retained_bytes"] >= pressure["dataset_limit_bytes"] * 0.95, pressure
                    elif label == "tidefs-bypassed":
                        assert all(p["counters"]["hits"] == 0 for p in phases.values()), phases
                    print(json.dumps(dict(carrier=label, scan=scan, round=seq, phases=phases)), flush=True)
    assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'reference remains imported'


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('runtime', type=Path)
    p.add_argument('--rounds', type=int, required=True)
    args = p.parse_args()
    for name in ('tidefs', 'runtime'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    assert __debug__
    main(args)
