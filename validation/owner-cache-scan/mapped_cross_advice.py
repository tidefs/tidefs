#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare sparse mapped reads on fixed local carriers with the same advice."""

import argparse
from contextlib import ExitStack, nullcontext
import json
import mmap
import os
from pathlib import Path
import random
import tempfile
from time import monotonic_ns

from cache_lifecycle import status
from concurrent_warm import cpu_steal, seed, tide_mount
from fixed_remount_timing import verify, zfs_remount
from mapped_read_advice import FILES, PAGE, WIDTH, reads
from rotated import CARRIERS, reference, scan
from warm_timing import capture, tracer


def owner_activity(pool):
    report = status(pool)
    cache = report['mounted_read_cache']
    coverage = dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True)
    assert cache['sampling'] == coverage and cache['import_id'], cache
    assert cache['retained_bytes'] >= FILES * WIDTH, cache
    keys = ('hits', 'hit_bytes', 'misses', 'fills', 'refused_fills', 'invalidations', 'evictions')
    return {key: cache['activity'][key] for key in keys}


def access(paths, bodies, offsets, advice, drop, trace):
    with ExitStack() as stack:
        mappings = []
        for path in paths:
            reader = stack.enter_context(path.open('rb', buffering=0))
            if drop:
                os.posix_fadvise(reader.fileno(), 0, WIDTH, os.POSIX_FADV_DONTNEED)
            view = stack.enter_context(mmap.mmap(reader.fileno(), WIDTH, access=mmap.ACCESS_READ))
            if advice == 'random':
                view.madvise(mmap.MADV_RANDOM)
            mappings.append(view)
        with capture(trace) if trace is not None else nullcontext():
            begin = monotonic_ns()
            for i, (view, body, offset) in enumerate(zip(mappings, bodies, offsets, strict=True)):
                assert view[offset:offset + PAGE] == body[offset:offset + PAGE], (paths[i], offset)
            elapsed = monotonic_ns() - begin
    result = dict(elapsed_ns=elapsed)
    if trace is not None:
        widths = reads((trace / 'trace').read_text())
        result.update(reply_widths=dict(sorted(widths.items())),
                      reply_bytes=sum(width * count for width, count in widths.items()))
    return result


def measure(paths, bodies, offsets, stats, advice, trace):
    result = {}
    for phase in ('after_advice', 'warm'):
        start = stats()
        result[phase] = access(paths, bodies, offsets, advice, phase == 'after_advice', trace)
        end = stats()
        result[phase]['activity'] = {key: end[key] - start[key] for key in end
                                      if key not in ('size', 'c', 'c_min', 'c_max')}
    return result


def run(cli, runtime, rounds):
    scan.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert not scan.zpool('list', '-Ho', 'name'), 'expected no unrelated ZFS pools'
    scan.configure('one')
    connections = Path('/sys/fs/fuse/connections')
    assert not list(connections.iterdir()), 'expected no unrelated FUSE connections'
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='mapped-cross-advice-', dir=runtime) as scratch, ExitStack() as cleanup:
        work = Path(scratch)
        pool = scan.Pool(cli, work / 'tidefs', b's')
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
        mounts = {
            'tidefs': lambda phase: tide_mount(pool, phase, '--read-only'),
            'openzfs': lambda _: zfs_remount(zfs, member, zfs_point),
            'ceph-fuse': lambda _: reference.ceph_mount(runtime, fuse_point, kernel=False),
            'ceph-kernel': lambda _: reference.ceph_mount(runtime, kernel_point, kernel=True),
        }
        stats = {
            'tidefs': lambda: owner_activity(pool),
            'openzfs': scan.arc_stats,
            'ceph-fuse': lambda: scan.ceph_stats(runtime / 'client.bench.asok'),
            'ceph-kernel': dict,  # No matched kernel client telemetry on this fixture.
        }
        with tracer(False) as trace:
            # Include readahead off the faulting thread; use one FUSE connection at a time.
            (trace / 'events/fuse/fuse_request_send/filter').write_text('opcode == 15\n')
            for trial in range(rounds):
                rng = random.Random(trial)
                offsets = [rng.randrange(2, WIDTH // PAGE - 2) * PAGE for _ in bodies]
                order = CARRIERS if trial < len(CARRIERS) else CARRIERS[::-1]
                shift = trial % len(order)
                for arm in order[shift:] + order[:shift]:
                    with mounts[arm](f'round-{trial}') as mounted:
                        fuse = arm in ('tidefs', 'ceph-fuse')
                        assert len(list(connections.iterdir())) == int(fuse), arm
                        verify(mounted, bodies)  # First seed the same read demand; file contents already synced.
                        paths = [mounted / f'entry-{i}' for i in range(len(bodies))]
                        modes = ('default', 'random') if (CARRIERS.index(arm) + trial) % 2 == 0 else ('random', 'default')
                        for advice in modes:
                            start_steal, start_ticks = cpu_steal()['cpu']
                            timed = measure(paths, bodies, offsets, stats[arm], advice, None)
                            last_steal, last_ticks = cpu_steal()['cpu']
                            row = dict(round=trial, carrier=arm, advice=advice, pages=len(bodies), timed=timed,
                                       steal_ticks=last_steal - start_steal, cpu_ticks=last_ticks - start_ticks)
                            if fuse:
                                traced = measure(paths, bodies, offsets, stats[arm], advice, trace)
                                if arm == 'tidefs':
                                    for phase, data in traced.items():
                                        delta = data['activity']
                                        assert delta['hit_bytes'] == data['reply_bytes'], data
                                        assert delta['hits'] == sum(data['reply_widths'].values()), data
                                        assert not any(v for k, v in delta.items() if k not in ('hits', 'hit_bytes')), data
                                        if phase == 'after_advice':
                                            assert data['reply_bytes'] >= PAGE * len(bodies), data
                                        else:
                                            assert not data['reply_bytes'], data
                                row['traced'] = traced
                            print(json.dumps(row), flush=True)
        for mount in mounts.values():
            with mount('verify') as mounted:
                verify(mounted, bodies)
    assert not scan.zpool('list', '-Ho', 'name') and not list(connections.iterdir())
    print(json.dumps(dict(verified_files=FILES * len(CARRIERS))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('tidefs', 'ceph_runtime'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--rounds', choices=range(1, 9), type=int, default=8)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.tidefs.resolve(strict=True), args.ceph_runtime.resolve(strict=True), args.rounds)
