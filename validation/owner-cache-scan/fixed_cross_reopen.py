#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare warm read-only reopens across four local carriers."""

import argparse
from collections import Counter
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import re
import tempfile

from concurrent_warm import seed, tide_mount
from fixed_remount_timing import FILES, read, sample, tide_remount, verify, zfs_remount
from open_close_paired import measure
from rotated import CARRIERS, reference, scan
from warm_timing import capture, tracer


def warm_reopens(mount, bodies, trial, arm, stats):
    assert os.statvfs(mount).f_flag & os.ST_RDONLY, mount
    paths = [mount / f'entry-{i}' for i in range(len(bodies))]
    order = list(range(len(paths)))
    random.Random(trial).shuffle(order)
    for _ in range(2):
        for i in order:
            assert read(paths[i], bodies[i]) == bodies[i], (arm, i)
    before = stats()
    result = measure(paths, bodies, order)
    after = stats()
    delta = {key: after[key] - before[key] for key in after if key not in ('size', 'c', 'c_min', 'c_max')}
    if arm == 'tidefs':
        assert not any(delta.values()), delta
    elif arm == 'openzfs':
        assert delta['demand_data_misses'] == 0, delta
    print(json.dumps(dict(round=trial, carrier=arm, activity=delta, **result)), flush=True)
    return paths, order


def check_fuse_requests(arm, trace, paths, bodies, order):
    # Separate untimed probe; include only requests sent by this reader.
    with capture(trace):
        for i in order:
            assert read(paths[i], bodies[i]) == bodies[i], (arm, i)
    raw = (trace / 'trace').read_text()
    entries = re.search(r'entries-in-buffer/entries-written: (\d+)/(\d+)', raw)
    events = re.findall(r'fuse_request_send: connection (\d+) req \d+ opcode \d+ \(([^)]+)\)', raw)
    assert entries and int(entries[1]) == int(entries[2]) == len(events), raw[:1024]
    assert len({conn for conn, _ in events}) <= 1, events
    counts = Counter(op for _, op in events)
    if arm == 'tidefs':
        assert counts['FUSE_OPEN'] == len(order) and counts['FUSE_READ'] == 0, counts
    print(json.dumps(dict(probe=arm, reads=len(order), caller_fuse_sends=counts)), flush=True)


def run(cli, runtime, rounds):
    scan.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert not scan.zpool('list', '-Ho', 'name'), 'expected no unrelated ZFS pools'
    scan.configure('one')
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='fixed-cross-reopen-', dir=runtime) as scratch, ExitStack() as cleanup:
        work = Path(scratch)
        pool = scan.Pool(cli, work / 'tidefs', b'w')
        cleanup.callback(pool.close)
        pool.seed()
        with tide_mount(pool, 'seed-files') as mounted:
            seed(mounted, bodies)
        zfs_dir, fuse_point, kernel_point = (work / name for name in ('zfs', 'ceph-fuse', 'ceph-kernel'))
        for path in (zfs_dir, fuse_point, kernel_point):
            path.mkdir()
        with reference.reference(zfs_dir) as (zfs, member, zfs_point):
            seed(zfs_point, bodies)
        with reference.ceph_mount(runtime, fuse_point, kernel=False, writable=True) as mounted:
            seed(mounted, bodies)
        socket = runtime / 'client.bench.asok'
        mounts = {
            'tidefs': lambda phase: tide_remount(pool, phase),
            'openzfs': lambda _: zfs_remount(zfs, member, zfs_point),
            'ceph-fuse': lambda _: reference.ceph_mount(runtime, fuse_point, kernel=False),
            'ceph-kernel': lambda _: reference.ceph_mount(runtime, kernel_point, kernel=True),
        }
        stats = {
            'tidefs': lambda: sample(pool),
            'openzfs': scan.arc_stats,
            'ceph-fuse': lambda: scan.ceph_stats(socket),
            'ceph-kernel': dict,
        }
        with tracer(False) as trace:
            events = trace / 'events' / 'fuse'
            (events / 'fuse_request_send' / 'filter').write_text(f'common_pid == {os.getpid()}\n')
            (events / 'fuse_request_end' / 'enable').write_text('0\n')
            for trial in range(rounds):
                order = CARRIERS if trial < len(CARRIERS) else CARRIERS[::-1]
                shift = trial % len(order)
                for arm in order[shift:] + order[:shift]:
                    with mounts[arm](f'round-{trial}') as mounted:
                        paths, indices = warm_reopens(mounted, bodies, trial, arm, stats[arm])
                        if arm in ('tidefs', 'ceph-fuse'):
                            check_fuse_requests(arm, trace, paths, bodies, indices)
        for mount in mounts.values():
            with mount('verify') as mounted:
                verify(mounted, bodies)
    assert not scan.zpool('list', '-Ho', 'name')
    print(json.dumps(dict(verified_files=FILES * len(CARRIERS))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'ceph_runtime'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=range(1, 9), default=8, type=int)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.ceph_runtime.resolve(strict=True), args.rounds)
