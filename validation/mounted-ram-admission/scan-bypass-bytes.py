#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check whole-file scan-bypass payload widths on live FUSE Pool status."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
from random import Random
import tempfile

from overlap_fixture import PAGE, WHOLE, read, seed_files
from run import Pool, ROOT, configure, require_private_runtime

FIELD = 'scan_bypassed_fill_bytes'
HOT = 127
PAD = 116 << 10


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
    for activity in activities:
        assert (FIELD not in activity) == legacy, activity
    return cache


def activity(cache, scope, count, size, legacy):
    assert cache[scope]['scan_bypasses'] == count, cache[scope]
    if not legacy:
        assert cache[scope][FIELD] == size, cache[scope]


def snapshot(cache):
    def counters(values):
        return {key: value for key, value in values.items() if not key.endswith('_ns')}

    return dict(activity=counters(cache['activity']), retired_activity=counters(cache['retired_activity']),
                retained_bytes=cache['retained_bytes'], residency=cache['residency'],
                datasets={('root' if row['dataset_id'].replace('-', '') == ROOT else 'child'):
                          dict(activity=counters(row['mount_activity']), retained_bytes=row['retained_bytes'],
                               residency=row['mount_residency']) for row in cache['datasets']})


def reads(root, files):
    for name, body in files.items():
        with (root / name).open('rb', buffering=0) as file:
            os.posix_fadvise(file.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
            read(file.fileno(), body)


def run(cli, scratch, legacy, reverse):
    require_private_runtime()
    configure('two')
    rng = Random(859)
    hot = [{f'hot-{i}': rng.randbytes(WHOLE) for i in range(HOT)} for _ in range(2)]
    for files in hot:
        files['pad'] = rng.randbytes(PAD)
    scan = [dict(wide=rng.randbytes(WHOLE), narrow=rng.randbytes(PAGE)),
            dict(narrow=rng.randbytes(PAGE), other=rng.randbytes(PAGE))]
    order = range(1, -1, -1) if reverse else range(2)
    with tempfile.TemporaryDirectory(prefix='scan-bypass-bytes-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'main', b'a')
        other = Pool(cli, Path(root) / 'other', b'b')
        for p in (pool, other):
            stack.callback(p.close)
            p.seed()
        pool.mount('seed-scan-files', '--options', 'noatime')
        child = pool.name + '/child'
        mount = Path(json.loads(pool.ctl('dataset', 'create', 'filesystem', child, '--json'))['mountpoint'])
        roots = (pool.mnt, mount)
        for i, path in enumerate(roots):
            seed_files(pool, {str(path / name): body for name, body in (hot[i] | scan[i]).items()})
        pool.export()
        pool.mount('measure', '--options', 'noatime')
        other.mount('separate-pool', '--options', 'noatime')
        independent = current(other, 1, legacy)
        for i in order:
            for _ in range(3):
                reads(roots[i], hot[i])
        ready = current(pool, 2, legacy)
        activity(ready, 'activity', 0, 0, legacy)
        activity(ready, 'retired_activity', 0, 0, legacy)
        prepared = snapshot(ready)
        assert set(prepared['datasets']) == {'root', 'child'}, prepared
        for row in prepared['datasets'].values():
            residency = row['residency']
            assert residency['whole_files'] == HOT + 1 and residency['windows'] == 0, row
            assert residency['two_chance_bytes'] == HOT * WHOLE + PAD, row
            assert 0 <= ready['dataset_limit_bytes'] - row['retained_bytes'] < PAGE, row
        observed = [prepared]
        count = size = 0
        before = ready
        for i in order:
            files = scan[i]
            reads(roots[i], dict(reversed(files.items())) if reverse else files)
            after = current(pool, 2, legacy)
            width = sum(map(len, files.values()))
            count += len(files)
            size += width
            activity(after, 'activity', count, size, legacy)
            activity(after, 'retired_activity', 0, 0, legacy)
            changes = dict(misses=len(files), miss_requested_bytes=width, refused_fills=len(files),
                           fills=0, fill_bytes=0, hits=0, evictions=0, sibling_grants=0)
            for key, value in changes.items():
                assert after['activity'][key] - before['activity'][key] == value, (key, before, after)
            now = snapshot(after)
            assert now['retained_bytes'] == prepared['retained_bytes'] and now['residency'] == prepared['residency'], now
            activity(now['datasets'][('root', 'child')[i]], 'activity', len(files), width, legacy)
            observed.append(now)
            before = after
        if not legacy:
            text = pool.status(text=True)
            assert f'{FIELD}={size}' in text.split(), text
        assert snapshot(current(other, 1, legacy)) == snapshot(independent)
        pool.ctl('fs', 'umount', child)
        retired = current(pool, 1, legacy)
        assert retired['activity'] == after['activity'], (after, retired)
        activity(retired, 'retired_activity', 2, 2 * PAGE, legacy)
        if not legacy:
            text = pool.status(text=True)
            assert f'{FIELD}={size}' in text.split() and f'{FIELD}={2 * PAGE}' in text.split(), text
        observed.append(snapshot(retired))
        reads(other.mnt, {'payload': other.payload})
        separate = current(other, 1, legacy)
        assert separate['activity']['fills'] - independent['activity']['fills'] == 1, separate
        activity(separate, 'activity', 0, 0, legacy)
        assert snapshot(current(pool, 1, legacy)) == observed[-1]
        observed.append(snapshot(separate))
        pool.export()
        pool.mount('fresh-read-only', '--read-only')
        fresh = current(pool, 2, legacy)
        assert fresh['import_id'] != retired['import_id'] and fresh['activity']['misses'] == 0, fresh
        activity(fresh, 'activity', 0, 0, legacy)
        activity(fresh, 'retired_activity', 0, 0, legacy)
        for i, path in enumerate(roots):
            assert os.statvfs(path).f_flag & os.ST_RDONLY, path
            reads(path, hot[i] | scan[i])
        print(json.dumps(dict(legacy=legacy, reverse=reverse, samples=observed,
                              mounted_reads=6 * (HOT + 1) + 5, read_only_files=2 * (HOT + 3))), flush=True)
        pool.export()
        other.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--legacy', action='store_true', help='require that an older owner omits the counter')
    parser.add_argument('--reverse', action='store_true', help='visit the child first and reverse the scan file order')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.legacy, args.reverse)
