#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare access after the last ordinary close of an unlinked file or directory."""
import argparse
from contextlib import ExitStack
import errno
import os
from pathlib import Path
import stat
import subprocess as sp
import tempfile
import time

from held_existence import ACL_NAME, WRITE_ACL, check_as_unprivileged
from symlink_hard_link import Pool, require_errno, require_private_runtime


def access_while_open(path, held, directory, grant):
    with ExitStack() as remaining:
        second = os.open(path, os.O_RDONLY)
        remaining.callback(os.close, second)
        with ExitStack() as editing:
            fd = os.open(path, os.O_RDONLY if directory else os.O_RDWR)
            editing.callback(os.close, fd)
            (path.rmdir if directory else path.unlink)()
            check_as_unprivileged(held, 0, errno.EACCES if grant else 0)
            if grant:
                os.setxattr(fd, ACL_NAME, WRITE_ACL)
                assert os.getxattr(second, ACL_NAME) == WRITE_ACL
            else:
                os.removexattr(fd, ACL_NAME)
                os.fchmod(fd, 0o700)
                require_errno(errno.ENODATA, os.getxattr, second, ACL_NAME)
        # Closing the editing descriptor is not the final release.
        check_as_unprivileged(held, 0, 0 if grant else errno.EACCES)
        return os.fstat(second)


def exercise(root, stock):
    with ExitStack() as held_fds:
        rows = []
        for directory in (False, True):
            for grant in (False, True):
                path = root / f'{"dir" if directory else "file"}-{"grant" if grant else "remove"}'
                if directory:
                    path.mkdir(mode=0o755)
                else:
                    path.write_bytes(b'old')
                if not grant:
                    os.setxattr(path, ACL_NAME, WRITE_ACL)
                held = os.open(path, os.O_PATH | os.O_NOFOLLOW)
                held_fds.callback(os.close, held)
                original = os.fstat(held)
                final = access_while_open(path, held, directory, grant)
                assert final.st_ino == original.st_ino and final.st_nlink == 0
                rows.append((path, held, final, directory, grant))
        time.sleep(5.25)  # Do not let a cached pre-close mode or ACL answer.
        for path, held, final, directory, grant in rows:
            current = os.fstat(held)
            assert (current.st_dev, current.st_ino, current.st_nlink) == (final.st_dev, final.st_ino, 0)
            if not stock:
                assert stat.S_IMODE(current.st_mode) == stat.S_IMODE(final.st_mode), (current, final)
            require_errno(errno.ENOENT, path.stat)
            if stock and not directory and not grant:
                # The earlier final-attribute fix carries this mode-only
                # file case. The other cases need the final ACL/attr pair.
                existence, write = 0, errno.EACCES
            elif stock:
                existence = write = errno.ENOENT
            else:
                existence, write = 0, 0 if grant else errno.EACCES
            check_as_unprivileged(held, existence, write)
            if directory:
                path.mkdir(mode=0o755)
            else:
                path.write_bytes(b'new')
            if not grant:
                os.setxattr(path, ACL_NAME, WRITE_ACL)
            assert path.stat().st_ino != final.st_ino
            check_as_unprivileged(held, existence, write)
            if not directory:
                assert path.read_bytes() == b'new'


def compare(cli, scratch, stock):
    require_private_runtime()
    assert os.geteuid() == 0, 'run as root to drop credentials in the child'
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='last-close-acl-', dir=scratch) as area:
        work = Path(area)
        ext4 = work / 'ext4'
        ext4.mkdir()
        exercise(ext4, False)
        print('ext4: final file and directory ACL decisions survive last close and name reuse', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'allow_other,noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                exercise(pool.mnt, stock)
                pool.export()
                verdict = 'stock ENOENT after last close' if stock else 'final file and directory ACLs preserved'
                print(f'{profile}: {verdict}', flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock', action='store_true', help='require detached access to return ENOENT after close')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.stock)
