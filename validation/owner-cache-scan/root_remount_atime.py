#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check root mount access times across carrier replacement under one owner."""

import argparse
import os
from pathlib import Path
import subprocess as sp
import tempfile

from cache_lifecycle import scan, unmount


OLD = 1_000_000_000
ATIME_FLAGS = {'noatime', 'nodiratime', 'relatime', 'strictatime'}


def flags(mount):
    options = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'VFS-OPTIONS'],
                              text=True, timeout=5)
    return sorted(set(options.strip().split(',')) & ATIME_FLAGS)


def observe(pool, directory):
    before = pool.file.stat(), directory.stat()
    with pool.file.open('rb', buffering=0) as reader:
        os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
        assert reader.read(len(pool.payload) + 1) == pool.payload
    assert os.listdir(directory) == []
    after = pool.file.stat(), directory.stat()
    for old, new in zip(before, after):
        assert (new.st_ino, new.st_mtime_ns, new.st_ctime_ns) == (
            old.st_ino, old.st_mtime_ns, old.st_ctime_ns,
        )
        assert new.st_atime_ns >= old.st_atime_ns
    return tuple(new.st_atime_ns > old.st_atime_ns for old, new in zip(before, after))


def run(cli, scratch, policy):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='root-remount-atime-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        dataset = pool.name + '/root'
        directory = pool.mnt / 'directory'
        try:
            pool.seed()
            pool.mount('initial', '--options', policy)
            pid = pool.owner.pid
            identity = pool.status()['pool_uuid']
            directory.mkdir()
            for path in (pool.file, directory):
                os.utime(path, ns=(OLD, OLD))
            initial_flags = flags(pool.mnt)
            initial = observe(pool, directory)
            print(f'initial: {initial_flags} advances(file,dir)={initial}', flush=True)
            assert initial == (True, 'nodiratime' not in policy)
            assert 'noatime' not in initial_flags
            assert ('nodiratime' in initial_flags) == ('nodiratime' in policy)
            assert ('relatime' in initial_flags) == (policy == 'relatime')

            for path in (pool.file, directory):
                os.utime(path, ns=(OLD, OLD))
            unmount(pool, dataset)
            pool.ctl('fs', 'mount', dataset, pool.mnt, '--read-only')
            readonly_flags = flags(pool.mnt)
            readonly = observe(pool, directory)
            print(f'read-only remount: {readonly_flags} advances(file,dir)={readonly}', flush=True)
            assert 'noatime' in readonly_flags and readonly == (False, False)
            assert (pool.file.stat().st_atime_ns, directory.stat().st_atime_ns) == (OLD, OLD)
            assert pool.status()['pool_uuid'] == identity
            assert pool.owner.pid == pid and pool.owner.poll() is None

            unmount(pool, dataset)
            pool.ctl('fs', 'mount', dataset, pool.mnt)
            remounted_flags = flags(pool.mnt)
            remounted = observe(pool, directory)
            print(f'writable remount: {remounted_flags} advances(file,dir)={remounted}', flush=True)
            assert pool.status()['pool_uuid'] == identity
            assert pool.owner.pid == pid and pool.owner.poll() is None
            timestamps = tuple(path.stat().st_atime_ns for path in (pool.file, directory))
            pool.export()
            pool.mount('cold', '--read-only')
            assert (pool.file.stat().st_atime_ns, directory.stat().st_atime_ns) == timestamps
            assert pool.file.read_bytes() == pool.payload
            pool.export()
            assert (remounted_flags, remounted) == (initial_flags, initial)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--policy', choices=('strictatime,nodiratime', 'relatime'), required=True)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.policy)
