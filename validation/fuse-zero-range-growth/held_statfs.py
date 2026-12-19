#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare filesystem statistics from O_PATH descriptors after unlink."""
import argparse
import errno
from contextlib import ExitStack
import os
from pathlib import Path
import subprocess as sp
import tempfile

from symlink_hard_link import Pool, require_errno, require_private_runtime, sync_dirs


def geometry(report):
    return report.f_blocks, report.f_bsize, report.f_frsize, report.f_flag, report.f_namemax


def check_fd(fd, root):
    report = os.fstatvfs(fd)
    expected = os.statvfs(root)
    assert geometry(report) == geometry(expected), (report, expected)
    assert report.f_blocks > 0 and report.f_frsize > 0, report
    assert 0 <= report.f_bavail <= report.f_bfree <= report.f_blocks, report
    assert 0 <= report.f_favail <= report.f_ffree <= report.f_files, report


def exercise(root, stock):
    regular = root / 'regular'
    symlink = root / 'link'
    regular.write_bytes(b'old file\n')
    symlink.symlink_to('not-present')
    with ExitStack() as stack:
        fds = []
        for path in (regular, symlink):
            fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
            stack.callback(os.close, fd)
            ino = os.fstat(fd).st_ino
            check_fd(fd, root)
            path.unlink()
            require_errno(errno.ENOENT, os.statvfs, path)
            if stock:
                require_errno(errno.ESTALE, os.fstatvfs, fd)
            else:
                check_fd(fd, root)
            fds.append((fd, ino, path))
        regular.write_bytes(b'replacement file\n')
        symlink.symlink_to('new-target')
        for fd, ino, path in fds:
            assert path.lstat().st_ino != ino
            if stock:
                require_errno(errno.ESTALE, os.fstatvfs, fd)
            else:
                check_fd(fd, root)
    sync_dirs(root)


def compare(cli, scratch, stock):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='held-statfs-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        exercise(ext4, False)
        print('ext4: held file and symlink descriptors report containing filesystem geometry', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            child = pool.row / 'child'
            child.mkdir()
            name = pool.name + '/limited'
            try:
                pool.seed()
                pool.mount('live', *options)
                pool.ctl('filesystem', 'create', name, '--no-mount', '--property', 'space.quota=16777216')
                pool.ctl('filesystem', 'mount', name, child)
                assert child.stat().st_dev != pool.mnt.stat().st_dev
                child_geometry = os.statvfs(child)
                root_geometry = os.statvfs(pool.mnt)
                assert 0 < child_geometry.f_blocks * child_geometry.f_frsize <= 16777216, child_geometry
                assert root_geometry.f_blocks * root_geometry.f_frsize > 16777216, root_geometry
                exercise(pool.mnt, stock)
                exercise(child, stock)
                pool.ctl('filesystem', 'unmount', name)
                pool.export()
                result = 'stock ESTALE' if stock else 'correct per-mount geometry and valid counters'
                print(f'{profile}: {result} on Pool root and quota-limited named mount', flush=True)
            finally:
                pool.close()
                if sp.run(['findmnt', '-rn', '-M', child], capture_output=True, timeout=5).returncode == 0:
                    sp.run(['umount', child], check=True, timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock', action='store_true', help='require the old detached fstatvfs ESTALE')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.stock)
