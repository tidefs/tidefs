#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the buffered manifest charge across a root carrier close."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile
from uuid import UUID

from cache_lifecycle import ROOT, scan, status, unmount

CHUNK = 128 << 10
SIZE = 8 * CHUNK


def probe(fd, data, chunk):
    start = chunk * CHUNK
    os.posix_fadvise(fd, start, CHUNK, os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, CHUNK, start) == data[start:start + CHUNK]


def charge(pool, label, dataset, expected=None):
    sample = status(pool)['mounted_read_cache']
    assert sample == pool.status()['mounted_read_cache'], label
    rows = {r['dataset_id']: r['buffered_manifest_bytes'] for r in sample['datasets']
            if r['buffered_manifest_bytes']}
    total = sample['buffered_manifest_bytes']
    assert total == sum(rows.values()) <= sample['retained_bytes'], (label, total, rows)
    if expected is not None:
        assert total == expected, (label, total, expected, rows)
    assert list(rows) == ([] if dataset is None else [dataset]), (label, total, rows)
    if dataset is not None:
        assert 0 < total <= 32 << 10, (label, total)
    print(f'{label}: {total} bytes', flush=True)
    return total


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='manifest-detach-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        child = pool.mnt / 'child'
        target = pool.name + '/child'
        child_file, root_file = child / 'manifest', pool.mnt / 'manifest'
        files = {path: hashlib.shake_256(label).digest(SIZE)
                 for path, label in ((child_file, b'child'), (root_file, b'root'))}
        try:
            pool.seed()
            pool.mount('seed-child', '--options', 'noatime')
            created = json.loads(pool.ctl('dataset', 'create', 'filesystem', target, '--json'))
            dataset = UUID(created['id']).hex
            assert dataset != ROOT and created['mountpoint'] == str(child), created
            for path, body in files.items():
                with path.open('xb', buffering=0) as writer:
                    assert writer.write(body) == len(body)
                    os.fsync(writer.fileno())
                fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
            pool.export()
            pool.mount('read-only', '--read-only', '--options', 'noatime')
            with root_file.open('rb', buffering=0) as reader:
                fd = reader.fileno()
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                probe(fd, files[root_file], 1)
                retained = charge(pool, 'root retained', ROOT)
                unmount(pool, target)
                charge(pool, 'child joined with root retained', ROOT, retained)
                sp.run(['umount', '--lazy', '--no-canonicalize', pool.mnt], check=True, timeout=15)
                assert not root_file.exists()
                unmount(pool, pool.name + '/root', expect_drain=True)
                probe(fd, files[root_file], 2)
                charge(pool, 'root still draining', ROOT, retained)
            unmount(pool, pool.name + '/root')
            charge(pool, 'root joined', None, 0)
            final = status(pool)['mounted_read_cache']
            assert final['datasets'] == [] and final['retained_bytes'] == 0, final
            coverage = final['sampling']
            assert coverage['sampled_mounts'] == coverage['unavailable_mounts'] == coverage['busy_mounts'] == 0, final
            pool.export()
            pool.mount('reimport', '--read-only')
            charge(pool, 'fresh Pool owner', None, 0)
            for path, body in files.items():
                assert path.read_bytes() == body, path
            pool.export()
        finally:
            pool.close()
    print(f'PASS: {len(files)} exact files after reimport', flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == 4096
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
