#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check invalidated cache entry bytes on live local FUSE Pools."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
from random import Random
from tempfile import TemporaryDirectory

from overlap_fixture import PAGE, WHOLE, open_reader, read, seed_files
from run import Pool, ROOT, configure, require_private_runtime

FIELD = 'invalidated_bytes'
BODY = 2 * PAGE
WINDOWS = ((0, PAGE), *((BODY * i, BODY) for i in range(1, 16, 2)))
PACKED = sum(n for _, n in WINDOWS) + 8  # the entry's compact occupancy bitmap
PRESSURE_FILES = 128  # 16 MiB of payload leaves no room for entry tables


def current(pool, mounts, legacy):
    report = pool.status()
    assert report['mounted_cache_host_admission'] == 'reserved', report
    cache = report['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=mounts, unavailable_mounts=0,
                                     busy_mounts=0, retired_activity_complete=True), cache
    for flag in ('--cache-only', '--cache-activity-only'):
        narrow = json.loads(pool.ctl('pool', 'status', pool.name, flag, '--json'))['mounted_read_cache']
        for key in ('activity', 'retired_activity', 'import_id'):
            assert narrow[key] == cache[key], (flag, key, cache, narrow)
    activities = [cache['activity'], cache['retired_activity']]
    activities.extend(row['mount_activity'] for row in cache['datasets'])
    assert all((FIELD not in activity) == legacy for activity in activities)
    text = pool.status(text=True).split()
    assert (f'{FIELD}={cache["activity"].get(FIELD)}' in text) == (not legacy), text
    return cache


def activity(cache, scope, count, size, legacy):
    stats = cache[scope]
    assert stats['invalidations'] == count, stats
    if not legacy:
        assert stats[FIELD] == size, stats


def stable(cache):
    def counters(row):
        return {key: value for key, value in row.items() if not key.endswith('_ns')}

    return dict(activity=counters(cache['activity']), retired_activity=counters(cache['retired_activity']),
                retained_bytes=cache['retained_bytes'], residency=cache['residency'],
                datasets={('root' if row['dataset_id'].replace('-', '') == ROOT else 'child'):
                          dict(activity=counters(row['mount_activity']), retained_bytes=row['retained_bytes'],
                               residency=row['mount_residency']) for row in cache['datasets']})


def run(pool, other, child, mount, files, legacy):
    pool.mount('measure', '--options', 'noatime')
    other.mount('separate', '--options', 'noatime')
    samples = {}
    reads = 0

    def sample(label, mounts, count, size):
        cache = current(pool, mounts, legacy)
        activity(cache, 'activity', count, size, legacy)
        assert cache['activity']['evicted_bytes'] == 0, cache
        samples[label] = stable(cache)
        return cache

    def check(fd, body, windows):
        nonlocal reads
        for offset, width in windows:
            read(fd, body[offset:offset + width], offset)
            reads += 1

    independent = stable(current(other, 1, legacy))
    sample('start', 2, 0, 0)
    root_file = pool.mnt / 'whole'
    packed_file = pool.mnt / 'packed'
    short_file = mount / 'short'
    after = files['short'][:-PAGE]
    with ExitStack() as stack:
        stack.enter_context(packed_file.open('r+b', buffering=0))
        packed_fd = open_reader(stack, pool, 'packed')
        whole_fd = open_reader(stack, pool, 'whole')
        with short_file.open('r+b', buffering=0) as writer:
            for _ in range(3):
                check(packed_fd, files['packed'], WINDOWS)
            check(whole_fd, files['whole'], ((0, WHOLE),))
            check(writer.fileno(), files['short'], ((0, len(files['short'])),))
            warm = sample('warm', 2, 0, 0)['residency']
            assert warm['whole_files'] == 2 and warm['whole_file_bytes'] == WHOLE + len(files['short']), warm
            assert warm['cluster_entries'] == 1 and warm['window_bytes'] == PACKED - 8, warm
            with root_file.open('r+b', buffering=0) as root_writer:
                assert root_writer.write(b'changed') == 7
                os.fsync(root_writer.fileno())
            refreshed = sample('refresh', 2, 0, 0)
            assert refreshed['activity']['file_refresh_bytes'] == 7, refreshed
            check(whole_fd, b'changed' + files['whole'][7:], ((0, WHOLE),))
            os.ftruncate(writer.fileno(), len(after))
            os.fsync(writer.fileno())
            truncated = sample('truncate', 2, 1, len(files['short']))
            assert truncated['residency']['whole_files'] == 1, truncated
            datasets = samples['truncate']['datasets']
            activity(datasets['root'], 'activity', 0, 0, legacy)
            os.ftruncate(writer.fileno(), len(after))
            os.fsync(writer.fileno())
            sample('repeat-truncate', 2, 1, len(files['short']))
            check(writer.fileno(), after, ((0, len(after)),))
            assert os.pread(writer.fileno(), PAGE, len(after)) == b''
    before_detach = sample('before-detach', 2, 1, len(files['short']))
    activity(samples['before-detach']['datasets']['child'], 'activity', 1, len(files['short']), legacy)
    pool.ctl('fs', 'umount', child)
    detached = sample('detach', 1, 1, len(files['short']))
    activity(detached, 'retired_activity', 1, len(files['short']), legacy)
    assert detached['activity'] == before_detach['activity'], (before_detach, detached)
    assert detached['residency']['window_bytes'] == PACKED - 8, detached
    pool.ctl('snapshot', 'rollback', pool.name + '@saved')
    rolled = sample('rollback', 1, 3, len(files['short']) + WHOLE + PACKED)
    assert rolled['residency']['whole_files'] == rolled['residency']['windows'] == 0, rolled
    assert rolled['retired_activity'] == detached['retired_activity'], rolled
    # Read the restored bytes through the same mounted owner first.
    with ExitStack() as stack:
        check(open_reader(stack, pool, 'whole'), files['whole'], ((0, WHOLE),))
        check(open_reader(stack, pool, 'packed'), files['packed'], WINDOWS)
    sample('rollback-read', 1, 3, len(files['short']) + WHOLE + PACKED)
    activity(samples['rollback-read']['datasets']['root'], 'activity', 2, WHOLE + PACKED, legacy)
    assert stable(current(other, 1, legacy)) == independent
    for i in range(PRESSURE_FILES + 1):
        with ExitStack() as stack:
            check(open_reader(stack, other, f'pressure-{min(i, PRESSURE_FILES - 1)}'),
                  files['whole'], ((0, WHOLE),))
    pressure = current(other, 1, legacy)
    activity(pressure, 'activity', 0, 0, legacy)
    assert pressure['activity']['evicted_bytes'] >= WHOLE, pressure
    samples['other-pressure'] = stable(pressure)
    assert stable(current(pool, 1, legacy)) == samples['rollback-read']
    pool.export()
    pool.mount('fresh-read-only', '--read-only')
    fresh = sample('reimport', 2, 0, 0)
    activity(fresh, 'retired_activity', 0, 0, legacy)
    assert fresh['import_id'] != rolled['import_id'] and fresh['activity']['misses'] == 0, fresh
    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    assert root_file.read_bytes() == files['whole']
    assert packed_file.read_bytes() == files['packed']
    assert short_file.read_bytes() == after
    print(json.dumps(dict(legacy=legacy, mounted_reads=reads, eof_checks=1, read_only_files=3, samples=samples)), flush=True)
    pool.export()
    other.export()


def main(args):
    require_private_runtime()
    configure('two')
    rng = Random(782)
    files = dict(whole=rng.randbytes(WHOLE), packed=rng.randbytes(2 << 20), short=rng.randbytes(2 * PAGE))
    builds = [(args.baseline, True), (args.candidate, False)]
    if args.candidate_first:
        builds.reverse()
    with TemporaryDirectory(prefix='invalidated-bytes-', dir=args.scratch) as root, ExitStack() as stack:
        root = Path(root)
        for index, (cli, legacy) in enumerate(builds):
            pool = Pool(cli, root / f'main-{index}', b'a')
            other = Pool(cli, root / f'other-{index}', b'b')
            for p in (pool, other):
                stack.callback(p.close)
                p.seed()
            pool.mount('seed-files', '--options', 'noatime')
            child = pool.name + '/child'
            mount = Path(json.loads(pool.ctl('dataset', 'create', 'filesystem', child, '--json'))['mountpoint'])
            seed_files(pool, {'whole': files['whole'], 'packed': files['packed'], str(mount / 'short'): files['short']})
            pool.ctl('snapshot', 'create', pool.name + '@saved')
            pool.export()
            other.mount('seed-pressure', '--options', 'noatime')
            seed_files(other, {f'pressure-{i}': files['whole'] for i in range(PRESSURE_FILES)})
            other.export()
            run(pool, other, child, mount, files, legacy)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--candidate-first', action='store_true')
    main(parser.parse_args())
