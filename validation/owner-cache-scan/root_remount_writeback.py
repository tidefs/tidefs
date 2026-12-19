#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check explicit kernel writeback on a replaced local FUSE root."""

import argparse
import errno
import os
from pathlib import Path
import re
import subprocess as sp
import tempfile

from cache_lifecycle import scan, unmount


WRITE_FLAGS = re.compile(r'fuse write start .*write_flags=0x([0-9a-f]+)')
WRITE_CACHE = 1  # FUSE_WRITE_CACHE


def write_and_sync(pool, log, patch):
    start = log.stat().st_size
    with pool.file.open('r+b', buffering=0) as writer:
        fd = writer.fileno()
        assert os.pwrite(fd, patch, 4096) == len(patch)
        os.fsync(fd)
    observed = [int(value, 16) for value in WRITE_FLAGS.findall(log.read_text()[start:])]
    assert observed, 'no ordinary FUSE WRITE reached the owner'
    assert pool.file.read_bytes() == pool.payload[:4096] + patch + pool.payload[4096 + len(patch):]
    return any(flags & WRITE_CACHE for flags in observed)


def rollback(pool, snapshot):
    result = sp.run([pool.cli, 'snapshot', 'rollback', snapshot], env=pool.env,
                    capture_output=True, text=True, timeout=30)
    if result.returncode == 0:
        assert "rolled back to snapshot 'before'" in result.stdout, result
        return False
    assert result.returncode == 1, result
    assert 'mounted kernel writeback cache may still own dirty pages' in result.stderr, result
    return True


def run(cli, scratch, requested):
    scan.require_private_runtime()
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='root-remount-writeback-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b'w')
        target = pool.name + '/root'
        snapshot = target + '@before'
        try:
            pool.seed()
            pool.env['TIDEFS_FUSE_OP_DIAGNOSTICS'] = '1'
            args = ['--writeback-cache'] if requested else []
            pool.mount('initial', '--coherency', 'writeback', '--options', 'noatime', *args)
            log = pool.row / 'initial.log'
            identity = pool.status()['pool_uuid']
            pid = pool.owner.pid
            pool.ctl('snapshot', 'create', snapshot)
            initial = write_and_sync(pool, log, b'initial explicit writeback')
            initial_refused = rollback(pool, snapshot)
            print(f'initial: cached write={initial}, rollback refused={initial_refused}', flush=True)
            assert (initial, initial_refused) == (requested, requested)
            before = pool.file.read_bytes()
            unmount(pool, target)
            pool.ctl('fs', 'mount', target, pool.mnt, '--read-only')
            assert pool.file.read_bytes() == before
            try:
                fd = os.open(pool.file, os.O_RDWR)
            except OSError as error:
                assert error.errno == errno.EROFS, error
            else:
                os.close(fd)
                raise AssertionError('read-only replacement accepted a write open')
            unmount(pool, target)
            pool.ctl('fs', 'mount', target, pool.mnt)
            assert pool.status()['pool_uuid'] == identity
            assert pool.owner.pid == pid and pool.owner.poll() is None
            patch = b'remount explicit writeback'
            remounted = write_and_sync(pool, log, patch)
            remounted_refused = rollback(pool, snapshot)
            print(f'remounted: cached write={remounted}, rollback refused={remounted_refused}', flush=True)
            expected = (pool.payload[:4096] + patch + pool.payload[4096 + len(patch):]
                        if remounted_refused else pool.payload)
            assert pool.file.read_bytes() == expected
            pool.export()
            pool.mount('cold', '--read-only')
            assert pool.file.read_bytes() == expected
            pool.export()
            assert (remounted, remounted_refused) == (requested, requested)
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--writeback-cache', action='store_true')
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.writeback_cache)
