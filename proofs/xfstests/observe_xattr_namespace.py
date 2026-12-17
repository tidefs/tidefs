#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check generic/097's attribute images on a private mounted filesystem."""

import argparse
import errno
import os
from pathlib import Path

from mount_witness import require_mount

NAME = 'xattr-namespace-097'
PAYLOAD = b'xattr namespace witness\n'
USER = {'user.colour': b'beige', 'user.vomit': b'pizza'}
TRUSTED = {'trusted.colour': b'marone', 'trusted.noise': b'whack'}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def check(fd, expected):
    names = {name for name in os.listxattr(fd) if name.startswith(('user.', 'trusted.'))}
    require(names == set(expected), f'unexpected xattr names: {sorted(names)}')
    for name, value in expected.items():
        require(os.getxattr(fd, name) == value, f'wrong value: {name}')
    for name in (USER | TRUSTED | {'trusted.vomit': b''}).keys() - expected.keys():
        try:
            os.getxattr(fd, name)
        except OSError as error:
            if error.errno != errno.ENODATA:
                raise
        else:
            raise RuntimeError(f'unexpected value: {name}')
    require(os.pread(fd, len(PAYLOAD) + 1, 0) == PAYLOAD, 'file data changed')


def run(phase, source, mount):
    root_fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
    try:
        require_mount('fuse', source, str(mount), root_fd)
        flags = os.O_NOFOLLOW | (os.O_RDONLY if phase == 'final' else os.O_RDWR)
        if phase == 'set':
            flags |= os.O_CREAT | os.O_EXCL
        fd = os.open(NAME, flags, 0o600, dir_fd=root_fd)
        try:
            require_mount('fuse', source, str(mount), fd)
            if phase == 'set':
                require(os.pwrite(fd, PAYLOAD, 0) == len(PAYLOAD), 'short witness write')
                for name in ('trusted.colour', 'user.colour', 'user.vomit', 'trusted.noise'):
                    os.setxattr(fd, name, (USER | TRUSTED)[name])
                check(fd, USER | TRUSTED)
            elif phase == 'remove':
                check(fd, USER | TRUSTED)
                os.removexattr(fd, 'trusted.colour')
                check(fd, USER | {'trusted.noise': TRUSTED['trusted.noise']})
                os.removexattr(fd, 'trusted.noise')
                check(fd, USER)
            else:
                require(os.fstatvfs(fd).f_flag & os.ST_RDONLY, 'final mount is not read-only')
                check(fd, USER)
            print(f'{phase}: inode {os.fstat(fd).st_ino}, exact attribute image and payload', flush=True)
        finally:
            os.close(fd)
    finally:
        os.close(root_fd)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('phase', choices=('set', 'remove', 'final'))
    parser.add_argument('source')
    parser.add_argument('mount', type=Path)
    args = parser.parse_args()
    run(args.phase, args.source, args.mount.resolve(strict=True))
