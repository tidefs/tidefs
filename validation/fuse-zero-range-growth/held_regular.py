#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare held regular-file attributes after unlink and name reuse."""
import argparse
from contextlib import ExitStack
import errno
import os
from pathlib import Path
import stat
import subprocess as sp
import tempfile
import time

from symlink_hard_link import Pool, require_errno, require_private_runtime, sync_dirs


def identity(info):
    return info.st_dev, info.st_ino, info.st_mode, info.st_uid, info.st_gid, info.st_size


def exercise(root, method, expect_stale):
    path = root / method
    alias = root / (method + '-alias')
    names = [path]
    with ExitStack() as stack:
        if method == 'mknod':
            os.mknod(path, stat.S_IFREG | 0o640)
            size = 0
        else:
            with path.open('xb') as writer:
                payload = b'old regular file\n'
                assert writer.write(payload) == len(payload)
                writer.flush()
                os.fsync(writer.fileno())
                size = len(payload)
        if method == 'link':
            os.link(path, alias)
            names.append(alias)
        fds = []
        for name in names:
            fd = os.open(name, os.O_PATH | os.O_NOFOLLOW)
            stack.callback(os.close, fd)
            fds.append(fd)
        old = os.fstat(fds[0])
        assert stat.S_ISREG(old.st_mode) and old.st_nlink == len(names) and old.st_size == size, old
        assert all(identity(os.fstat(fd)) == identity(old) for fd in fds)
        for name in names:
            name.unlink()
            require_errno(errno.ENOENT, name.lstat)
        # Wait past the writeback attribute TTL, not just for name eviction.
        time.sleep(5.25)
        for replaced in (False, True):
            if replaced:
                path.write_bytes(b'new\n')
                new = path.lstat()
                assert new.st_ino != old.st_ino and new.st_nlink == 1 and new.st_size == 4, new
            for fd in fds:
                if expect_stale:
                    require_errno(errno.ESTALE, os.fstat, fd)
                else:
                    info = os.fstat(fd)
                    assert identity(info) == identity(old) and info.st_nlink == 0, (method, old, info)
        path.unlink()
    sync_dirs(root)


def compare(cli, scratch, stock):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    methods = ('create', 'mknod', 'link')
    with tempfile.TemporaryDirectory(prefix='held-regular-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        for method in methods:
            exercise(ext4, method, False)
        print('ext4: held regular-file descriptors keep original identity and size with zero links', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                for method in methods:
                    stale = stock and profile == 'writeback'
                    exercise(pool.mnt, method, stale)
                    outcome = 'stock ESTALE' if stale else 'retained identity, size and zero links'
                    print(f'{profile} {method}, before and after pathname reuse: {outcome}', flush=True)
                pool.export()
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
