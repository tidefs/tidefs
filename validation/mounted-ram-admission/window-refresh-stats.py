#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check packed read-window refresh counters on two live writable Pools."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

from run import Pool, configure, require_private_runtime

spec = importlib.util.spec_from_file_location('pressure', Path(__file__).with_name('writable-refresh-pressure.py'))
pressure = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pressure)
PAGE = pressure.PAGE
FIELDS = ('window_refreshes', 'window_refresh_bytes')


def check(pool, phase, want, mounts=1, windows=None):
    report = pool.status()['mounted_read_cache']
    assert report['sampling'] == dict(sampled_mounts=mounts, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), report
    assert tuple(report['activity'][k] for k in FIELDS) == want, report
    text = pool.status(text=True).splitlines()
    [total] = [line for line in text if 'activity since import:' in line]
    tokens = {f'{k}={v}' for k, v in zip(FIELDS, want)}
    assert tokens.issubset(total.split()), total
    if windows is not None:
        assert report['residency']['windows'] == windows, report
        if windows:
            [row] = report['datasets']
            assert tuple(row['mount_activity'][k] for k in FIELDS) == want, row
            [dataset] = [line for line in text if 'active mounts:' in line and row['dataset_id'] in line]
            assert tokens.issubset(dataset.split()), dataset
        else:
            assert report['retained_bytes'] == 0, report
    print(json.dumps(dict(phase=phase, operations=want[0], copied=want[1],
                          windows=report['residency']['windows'], retained_bytes=report['retained_bytes'])), flush=True)


def patch(writer, body, offset, data):
    assert os.pwrite(writer, data, offset) == len(data)
    os.fsync(writer)
    return body[:offset] + data + body[offset + len(data):]


def run(cli, scratch):
    require_private_runtime()
    configure('two')
    with tempfile.TemporaryDirectory(prefix='refresh-stats-', dir=scratch) as root, ExitStack() as cleanup:
        first = Pool(cli, Path(root) / 'first', b'a')
        other = Pool(cli, Path(root) / 'other', b'b')
        for pool in (first, other):
            cleanup.callback(pool.close)
        body = pressure.seed(first, 420, False)
        peer = pressure.seed(other, 421, False)
        for pool in (first, other):
            pool.mount('writable-stats', '--options', 'noatime')
            assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
            assert pool.status()['mounted_cache_host_admission'] == 'reserved'
        path = first.mnt / 'hot'
        with path.open('r+b', buffering=0) as writer:
            # Leave a gap between 4 KiB windows. The crossing write copies
            # two resident slices and skips a whole uncached page in between.
            pages = [i * PAGE for i in (64, 66, 68, 70, 72, 74, 76, 78)]
            for i in range(3):
                with path.open('rb', buffering=0) as reader:
                    os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                    read = pressure.demand.read_group(first, reader.fileno(), body, pages, advised=False)
                    assert read['window_hits'] == (len(pages) if i == 2 else 0), read
            os.fsync(writer.fileno())
            check(first, 'sync only', (0, 0), windows=len(pages))
            body = patch(writer.fileno(), body, 17 * PAGE + 29, b'disjoint')
            check(first, 'disjoint keeps windows', (0, 0), windows=len(pages))
            body = patch(writer.fileno(), body, 64 * PAGE + 23, b'overlap!')
            check(first, 'one window', (1, 8), windows=len(pages))
            data = b'Z' * (PAGE + 11)
            body = patch(writer.fileno(), body, 65 * PAGE - 5, data)
            check(first, 'two windows across a gap', (2, 19), windows=len(pages))
            with path.open('rb', buffering=0) as reader:
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                read = pressure.demand.read_group(first, reader.fileno(), body, pages, advised=False)
                assert read['window_hits'] == len(pages), read
            check(other, 'peer unchanged', (0, 0), windows=0)
            body = patch(writer.fileno(), body, 64 * PAGE, b'C' * (16 * 1024 + 1))
            check(first, 'over cap evicts', (2, 19), windows=0)
        sp.run(['umount', '--no-canonicalize', first.mnt], check=True, timeout=15)
        # The kernel unmount can return while the owner is still draining.
        cmd = [first.cli, 'fs', 'umount', first.name + '/root']
        deadline = time.monotonic() + 10
        while True:
            reply = sp.run(cmd, env=first.env, capture_output=True, text=True, timeout=5)
            if reply.returncode == 0:
                break
            assert 'live Pool owner busy; retry filesystem unmount' in reply.stderr, reply.stderr
            assert first.owner.poll() is None and time.monotonic() < deadline, reply.stderr
            time.sleep(.025)
        check(first, 'retired mount', (2, 19), mounts=0, windows=0)
        first.export()
        for pool, expected in ((first, body), (other, peer)):
            if pool.owner is not None:
                pool.export()
            pool.mount('fresh-stats', '--read-only')
            check(pool, 'fresh import', (0, 0), windows=0)
            assert (pool.mnt / 'hot').read_bytes() == expected
            pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
