#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check warm buffered reopens before and after a managed root remount."""

import argparse
import os
from pathlib import Path
import tempfile

from cache_lifecycle import scan, status, unmount


def sample(pool):
    report = status(pool)
    cache = report['mounted_read_cache']
    assert cache['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                     retired_activity_complete=True), cache
    return report['pool_uuid'], cache['activity']


def read(path, body):
    with path.open('rb', buffering=0) as reader:
        os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
        assert os.pread(reader.fileno(), len(body), 0) == body
        assert os.pread(reader.fileno(), 1, len(body)) == b''


def count(pool, label, body, kernel_retained):
    for _ in range(2):
        read(pool.file, body)
    uuid, before = sample(pool)
    for _ in range(8):
        read(pool.file, body)
    same, after = sample(pool)
    assert same == uuid
    delta = {key: after[key] - before[key] for key in ('hits', 'misses', 'fills')}
    print(f'{label}: {delta}', flush=True)
    assert delta['hits'] + delta['misses'] == (0 if kernel_retained else 8), (label, delta)
    return uuid


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='fixed-root-remount-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        dataset = pool.name + '/root'
        try:
            pool.seed()
            pool.mount('fixed', '--read-only')
            uuid = count(pool, 'fixed import', pool.payload, True)
            unmount(pool, dataset)
            pool.ctl('fs', 'mount', dataset, pool.mnt, '--read-only')
            assert count(pool, 'fixed remount', pool.payload, True) == uuid
            pool.export()

            pool.mount('mutable', '--options', 'noatime')
            updated = b'changed!' + pool.payload[8:]
            with pool.file.open('r+b', buffering=0) as writer:
                assert writer.write(updated[:8]) == 8
                os.fsync(writer.fileno())
            assert count(pool, 'writable import', updated, False) == uuid
            unmount(pool, dataset)
            pool.ctl('fs', 'mount', dataset, pool.mnt, '--read-only')
            assert count(pool, 'read-only carrier on writable import', updated, False) == uuid
            pool.export()
            pool.mount('verify', '--read-only')
            assert pool.file.read_bytes() == updated
            pool.export()
        finally:
            pool.close()
    print('PASS: exact bytes on reimport', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
