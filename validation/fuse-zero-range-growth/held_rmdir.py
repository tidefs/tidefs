#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare descriptor attributes after removing an empty directory."""
import argparse
import errno
import os
from pathlib import Path
import stat
import subprocess as sp
import tempfile
import time

from symlink_hard_link import Pool, require_errno, require_private_runtime, sync_dirs


def require_old_dir(fd, old):
    info = os.fstat(fd)
    assert (info.st_ino, info.st_dev, info.st_mode, info.st_nlink) == (
        old.st_ino, old.st_dev, old.st_mode, 0), (old, info)


def exercise(root, stale):
    path = root / 'directory'
    path.mkdir(mode=0o700)
    # Open immediately, so kernel writeback can reuse the mkdir entry.
    fd = os.open(path, os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        old = os.fstat(fd)
        assert stat.S_ISDIR(old.st_mode) and old.st_nlink == 2, old
        path.rmdir()
        require_errno(errno.ENOENT, path.lstat)
        # Do not let a cached pre-unlink Linux attribute reply satisfy this check.
        time.sleep(5.25)
        if stale:
            require_errno(errno.ESTALE, os.fstat, fd)
        else:
            require_old_dir(fd, old)
        path.mkdir(mode=0o755)
        replacement = path.lstat()
        assert replacement.st_ino != old.st_ino and replacement.st_nlink == 2, replacement
        if stale:
            require_errno(errno.ESTALE, os.fstat, fd)
        else:
            require_old_dir(fd, old)
    finally:
        os.close(fd)
    sync_dirs(root)


def compare(cli, scratch, stock):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='held-rmdir-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        exercise(ext4, False)
        print('ext4: held directory retains inode, mode and zero link count', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            stale = stock and profile == 'writeback'
            try:
                pool.seed()
                pool.mount('live', *options)
                exercise(pool.mnt, stale)
                pool.export()
                outcome = 'stock ESTALE' if stale else 'retained inode, mode and zero link count'
                print(f'{profile}: {outcome}', flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock', action='store_true', help='require detached writeback fstat ESTALE')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.stock)
