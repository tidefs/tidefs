#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check readlinkat on a no-follow descriptor after the last unlink."""
import argparse
import errno
import os
from pathlib import Path
import subprocess as sp
import tempfile

from symlink_hard_link import Pool, TARGETS, require_errno, require_private_runtime, require_symlink, sync_dirs


def held_target(fd, size):
    # Python's bytes + dir_fd form calls readlinkat(fd, "", ...).
    data = os.readlink(b'', dir_fd=fd)
    assert len(data) == size, data
    return data


def exercise(root, stock):
    replacement = b'replacement-\xfe'
    for i, target in enumerate(TARGETS):
        source = os.fsencode(root / f'original-{i}')
        alias = os.fsencode(root / f'alias-{i}')
        os.symlink(target, source)
        os.link(source, alias, follow_symlinks=False)
        ino = os.lstat(source).st_ino
        # Open without reading the target; the first readlinkat must go to
        # the filesystem after unlink, not hit previously cached bytes.
        first = os.open(source, os.O_PATH | os.O_NOFOLLOW)
        second = os.open(alias, os.O_PATH | os.O_NOFOLLOW)
        try:
            os.unlink(source)
            before = os.fstat(first)
            assert (before.st_ino, before.st_nlink, before.st_size) == (ino, 1, len(target)), before
            os.unlink(alias)
            for path in (source, alias):
                require_errno(errno.ENOENT, os.lstat, path)
                require_errno(errno.ENOENT, os.readlink, path)
            if stock:
                require_errno(errno.ENOENT, held_target, first, len(target))
                require_errno(errno.ENOENT, held_target, second, len(target))
            else:
                assert held_target(first, len(target)) == target
                assert held_target(second, len(target)) == target
            if not stock:
                for fd in (first, second):
                    info = os.fstat(fd)
                    assert (info.st_ino, info.st_nlink, info.st_size) == (ino, 0, len(target)), info
            os.symlink(replacement, source)
            new = os.lstat(source).st_ino
            assert new != ino
            require_symlink(source, new, 1, replacement)
            os.close(first)
            first = None
            if stock:
                require_errno(errno.ENOENT, held_target, second, len(target))
            else:
                assert held_target(second, len(target)) == target
        finally:
            if first is not None:
                os.close(first)
            os.close(second)
        require_symlink(source, new, 1, replacement)
    sync_dirs(root)
    return replacement


def compare(cli, scratch, stock):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='held-symlink-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        exercise(ext4, False)
        print('ext4: both held descriptors retain the exact unlinked symlink targets', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                uuid = pool.status()['pool_uuid']
                replacement = exercise(pool.mnt, stock)
                pool.export()
                pool.mount('reopen', *options, '--read-only')
                assert pool.status()['pool_uuid'] == uuid
                for i in range(len(TARGETS)):
                    require_errno(errno.ENOENT, os.lstat, pool.mnt / f'alias-{i}')
                    assert os.readlink(os.fsencode(pool.mnt / f'original-{i}')) == replacement
                pool.export()
                result = 'stock ENOENT for held targets' if stock else 'exact detached target bytes and replacement'
                print(f'{profile}: {result}; names correct after clean reopen', flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock', action='store_true', help='require the old held-readlink ENOENT')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.stock)
