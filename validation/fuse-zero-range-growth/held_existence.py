#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare existence checks on detached O_PATH descriptors with ext4."""
import argparse
import ctypes
import errno
import os
from pathlib import Path
import struct
import subprocess as sp
import tempfile
import time
import traceback

from symlink_hard_link import Pool, require_errno, require_private_runtime


# Linux AT_EMPTY_PATH; glibc routes this flag to faccessat2.
AT_EMPTY_PATH = 0x1000
FACCESSAT = ctypes.CDLL(None, use_errno=True).faccessat
FACCESSAT.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_int]
FACCESSAT.restype = ctypes.c_int
ACL_NAME = 'system.posix_acl_access'
UNPRIVILEGED = 65534
NO_ID = 2**32 - 1
# The named user may write, while an unrelated user and the owning group may not.
WRITE_ACL = struct.pack('<I', 2) + b''.join(struct.pack('<HHI', *entry) for entry in (
    (1, 7, NO_ID), (2, 2, UNPRIVILEGED), (4, 0, NO_ID), (16, 2, NO_ID), (32, 0, NO_ID),
))


def access_errno(fd, mode):
    if FACCESSAT(fd, b'', mode, AT_EMPTY_PATH) == 0:
        return 0
    return ctypes.get_errno()


def check_as_unprivileged(fd, want_existence, want_write):
    # The child inherits the O_PATH fd, not a file or directory handle in
    # the daemon. Check both existence and the kernel's ACL decision.
    child = os.fork()
    if child == 0:
        try:
            os.setgroups([])
            os.setgid(UNPRIVILEGED)
            os.setuid(UNPRIVILEGED)
            existence = access_errno(fd, os.F_OK)
            write = access_errno(fd, os.W_OK)
            assert existence == want_existence, (existence, want_existence)
            assert write == want_write, (write, want_write)
        except BaseException:
            traceback.print_exc()
            os._exit(1)
        os._exit(0)
    _, status = os.waitpid(child, 0)
    assert status == 0, (status, want_existence, want_write)


def exercise(root, stock):
    descriptors = []
    try:
        for directory in (False, True):
            for acl in (False, True):
                path = root / f'{"dir" if directory else "file"}-{"acl" if acl else "mode"}'
                if directory:
                    path.mkdir(mode=0o755)
                else:
                    path.write_bytes(b'old')
                    path.chmod(0o644)
                if acl:
                    os.setxattr(path, ACL_NAME, WRITE_ACL)
                    assert os.getxattr(path, ACL_NAME) == WRITE_ACL
                else:
                    require_errno(errno.ENODATA, os.getxattr, path, ACL_NAME)
                fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
                descriptors.append((path, fd, path.stat(), directory, acl))
                assert os.fstat(fd).st_ino == path.stat().st_ino
                check_as_unprivileged(fd, 0, 0 if acl else errno.EACCES)
        for path, _, _, directory, _ in descriptors:
            (path.rmdir if directory else path.unlink)()
        time.sleep(5.25)  # Do not let a cached pre-unlink attr answer.
        for path, fd, before, directory, acl in descriptors:
            require_errno(errno.ENOENT, path.stat)
            after = os.fstat(fd)
            assert (after.st_dev, after.st_ino, after.st_nlink) == (before.st_dev, before.st_ino, 0)
            want_existence = errno.ENOENT if stock else 0
            want_write = errno.ENOENT if stock else (0 if acl else errno.EACCES)
            check_as_unprivileged(fd, want_existence, want_write)
            if directory:
                path.mkdir(mode=0o755)
            else:
                path.write_bytes(b'new')
            if not acl:
                os.setxattr(path, ACL_NAME, WRITE_ACL)
            assert path.stat().st_ino != before.st_ino
            assert os.fstat(fd).st_ino == before.st_ino
            check_as_unprivileged(fd, want_existence, want_write)
            if not directory:
                assert path.read_bytes() == b'new'
    finally:
        for _, fd, _, _, _ in descriptors:
            os.close(fd)


def compare(cli, scratch, stock):
    require_private_runtime()
    assert os.geteuid() == 0, 'run as root to drop credentials in the child'
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='held-existence-', dir=scratch) as area:
        work = Path(area)
        ext4 = work / 'ext4'
        ext4.mkdir()
        exercise(ext4, False)
        print('ext4: both detached descriptors still identify existing inodes', flush=True)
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
                verdict = 'stock ENOENT' if stock else 'both detached descriptors exist'
                print(f'{profile}: {verdict} after expiry and pathname reuse', flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--stock', action='store_true', help='require detached F_OK to return ENOENT')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.stock)
