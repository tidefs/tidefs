#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare held FIFO and pathname Unix-socket attributes after unlink."""
import argparse
from contextlib import ExitStack
import errno
import os
from pathlib import Path
import socket
import stat
import subprocess as sp
import tempfile
import time

from symlink_hard_link import Pool, require_errno, require_private_runtime, sync_dirs


def identity(info):
    return info.st_dev, info.st_ino, info.st_mode, info.st_uid, info.st_gid


def exercise(kind, with_alias, stock):
    source = Path('source')
    alias = Path('alias')
    with ExitStack() as stack:
        def create():
            if kind == stat.S_IFIFO:
                os.mkfifo(source, 0o640)
            else:
                listener = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
                listener.bind(str(source))

        create()
        names = [source]
        if with_alias:
            os.link(source, alias)
            names.append(alias)
        fds = []
        for path in names:
            # Open immediately, so kernel writeback can reuse the entry reply.
            fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
            stack.callback(os.close, fd)
            fds.append(fd)
        old = os.fstat(fds[0])
        assert stat.S_IFMT(old.st_mode) == kind and old.st_nlink == len(names), old
        assert all(identity(os.fstat(fd)) == identity(old) for fd in fds)
        for path in names:
            path.unlink()
            require_errno(errno.ENOENT, path.lstat)
        # Do not let a cached pre-unlink Linux attribute reply satisfy this check.
        time.sleep(5.25)
        for phase in ('unlinked', 'recreated'):
            if phase == 'recreated':
                create()
                new = source.lstat()
                assert new.st_ino != old.st_ino and new.st_nlink == 1, new
            for fd in fds:
                if stock:
                    require_errno(errno.ESTALE, os.fstat, fd)
                else:
                    info = os.fstat(fd)
                    assert identity(info) == identity(old) and info.st_nlink == 0, (old, info)
        source.unlink()


def check_mount(root, stale):
    cwd = os.getcwd()
    os.chdir(root)  # Keep AF_UNIX bind names short regardless of the scratch path.
    try:
        for kind in (stat.S_IFIFO, stat.S_IFSOCK):
            for with_alias in (False, True):
                exercise(kind, with_alias, stale)
    finally:
        os.chdir(cwd)
    sync_dirs(root)


def compare(cli, scratch, stock):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='held-ipc-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        check_mount(ext4, False)
        print('ext4: held FIFO and socket descriptors keep original identity with zero links', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            stale = stock and profile == 'writeback'
            try:
                pool.seed()
                pool.mount('live', *options)
                check_mount(pool.mnt, stale)
                pool.export()
                outcome = 'stock ESTALE' if stale else 'retained identity and zero links'
                print(f'{profile}: FIFO and socket, before and after pathname reuse: {outcome}', flush=True)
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
