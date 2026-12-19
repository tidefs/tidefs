#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check request widths on read-cache misses through live FUSE Pool status."""

import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import tempfile

from overlap_fixture import open_reader, read
from run import Pool, configure, require_private_runtime

FIELD = 'miss_requested_bytes'
SMALL = bytes(range(256)) * 32
LARGE = bytes(range(255, -1, -1)) * 512


def current(pool, mounts, legacy):
    report = pool.status()['mounted_read_cache']
    assert report['sampling'] == dict(sampled_mounts=mounts, unavailable_mounts=0,
                                      busy_mounts=0, retired_activity_complete=True), report
    for flag in ('--cache-only', '--cache-activity-only'):
        narrow = json.loads(pool.ctl('pool', 'status', pool.name, flag, '--json'))['mounted_read_cache']
        for key in ('activity', 'retired_activity', 'import_id'):
            assert narrow[key] == report[key], (flag, key, report, narrow)
    for key in ('activity', 'retired_activity'):
        assert (FIELD not in report[key]) == legacy, report[key]
    return report


def probe(pool, expected, name, mounts, legacy, hits=False):
    before = current(pool, mounts, legacy)['activity']
    with ExitStack() as stack:
        fd = open_reader(stack, pool, name)
        read(fd, expected)
        after = current(pool, mounts, legacy)['activity']
        assert after['hits'] - before['hits'] == int(hits), (before, after)
        assert after['misses'] - before['misses'] == int(not hits), (before, after)
        assert after['hit_bytes'] - before['hit_bytes'] == (len(expected) if hits else 0), (before, after)
        if not legacy:
            assert after[FIELD] - before[FIELD] == (0 if hits else len(expected)), (before, after)
    print(json.dumps(dict(width=len(expected), hit=hits, miss_bytes_delta=None if legacy else
                          after[FIELD] - before[FIELD])), flush=True)
    return after


def run(cli, scratch, legacy):
    require_private_runtime()
    configure('two')
    with tempfile.TemporaryDirectory(prefix='miss-request-bytes-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(cli, Path(root) / 'main', b'a')
        other = Pool(cli, Path(root) / 'other', b'b')
        for p in (pool, other):
            stack.callback(p.close)
            p.seed()
        pool.mount('seed-widths', '--options', 'noatime')
        child = pool.name + '/child'
        mount = Path(json.loads(pool.ctl('dataset', 'create', 'filesystem', child, '--json'))['mountpoint'])
        assert (mount / 'small').write_bytes(SMALL) == len(SMALL)
        assert (pool.mnt / 'large').write_bytes(LARGE) == len(LARGE)
        pool.export()
        pool.mount('read-widths', '--options', 'noatime')
        other.mount('separate-pool', '--options', 'noatime')
        for p in (pool, other):
            assert p.status()['mounted_cache_host_admission'] == 'reserved'
        initial = current(pool, 2, legacy)
        other_initial = current(other, 1, legacy)
        probe(pool, LARGE, 'large', 2, legacy)
        probe(pool, LARGE, 'large', 2, legacy, hits=True)
        assert current(other, 1, legacy)['activity'] == other_initial['activity']
        with ExitStack() as child_stack:
            fd = child_stack.enter_context((mount / 'small').open('rb', buffering=0)).fileno()
            read(fd, SMALL)
            before = current(pool, 2, legacy)
            assert before['activity']['misses'] - initial['activity']['misses'] == 2, before
            if not legacy:
                assert before['activity'][FIELD] - initial['activity'][FIELD] == len(LARGE) + len(SMALL), before
                assert before['retired_activity'][FIELD] == 0, before
                assert f'{FIELD}={before["activity"][FIELD]}' in pool.status(text=True).split(), before
        pool.ctl('fs', 'umount', child)
        retired = current(pool, 1, legacy)
        assert retired['activity'] == before['activity'], (before, retired)
        assert retired['retired_activity']['misses'] == 1, retired
        if not legacy:
            assert retired['retired_activity'][FIELD] == len(SMALL), retired
        assert current(other, 1, legacy)['activity'] == other_initial['activity']
        probe(other, other.payload, 'payload', 1, legacy)
        assert current(pool, 1, legacy)['activity'] == retired['activity']
        pool.export()
        pool.mount('fresh-read-only', '--read-only')
        fresh = current(pool, 2, legacy)
        assert fresh['import_id'] != retired['import_id'] and fresh['activity']['misses'] == 0, fresh
        if not legacy:
            assert fresh['activity'][FIELD] == fresh['retired_activity'][FIELD] == 0, fresh
        assert (pool.mnt / 'large').read_bytes() == LARGE
        assert (mount / 'small').read_bytes() == SMALL
        print(json.dumps(dict(legacy=legacy, checked_files=2, pool_misses=retired['activity']['misses'],
                              pool_bytes=retired['activity'].get(FIELD), retired_bytes=retired['retired_activity'].get(FIELD))),
              flush=True)
        pool.export()
        other.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--legacy', action='store_true', help='require that an older owner omits the counter')
    args = parser.parse_args()
    assert __debug__
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.legacy)
