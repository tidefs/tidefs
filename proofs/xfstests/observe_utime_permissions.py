#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check generic/087's timestamp permission matrix on a private FUSE mount."""
import argparse
import errno
import os
from pathlib import Path
import stat
import time

from mount_witness import require_mount


OWNER = 99
OTHER = 100
GROUP = 99
BEFORE = (1_123_456_789, 2_987_654_321)
EXPLICIT = (11_123_456_789, 12_987_654_321)
DATA = b'generic/087 timestamp permission witness\n'
CASES = (
    ('owner-now', OWNER, 0o600, None, 0),
    ('owner-explicit', OWNER, 0o600, EXPLICIT, 0),
    ('no-write-now', OTHER, 0o600, None, errno.EACCES),
    ('no-write-explicit', OTHER, 0o600, EXPLICIT, errno.EPERM),
    ('group-write-now', OTHER, 0o660, None, 0),
    ('group-write-explicit', OTHER, 0o660, EXPLICIT, errno.EPERM),
)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def set_times(root, name, uid, times):
    child = os.fork()
    if child == 0:
        try:
            os.setgroups([])
            os.setgid(GROUP)
            os.setuid(uid)
            require(os.getresuid() == (uid,) * 3 and os.getresgid() == (GROUP,) * 3 and
                    not os.getgroups(), 'credentials were not dropped')
            try:
                if times is None:
                    os.utime(name, None, dir_fd=root, follow_symlinks=False)
                else:
                    os.utime(name, ns=times, dir_fd=root, follow_symlinks=False)
            except OSError as error:
                os._exit(error.errno)
            os._exit(0)
        except Exception as error:
            os.write(2, f'{name}: setup failed: {error}\n'.encode())
            os._exit(125)
    _, status = os.waitpid(child, 0)
    return os.waitstatus_to_exitcode(status)


def attributes(st):
    return st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns


def check(root, source, mount, label, uid, mode, times, expected):
    name = f'utime-{label}'
    fd = os.open(name, os.O_CREAT | os.O_EXCL | os.O_RDWR, mode, dir_fd=root)
    try:
        require_mount('fuse', source, mount, fd)
        require(os.write(fd, DATA) == len(DATA), f'{label}: short fixture write')
        os.fchown(fd, OWNER, GROUP)
        os.fchmod(fd, mode)
        os.utime(fd, ns=BEFORE)
        os.fsync(fd)
        before = os.fstat(fd)
        identity = (before.st_dev, before.st_ino)
        require((before.st_uid, before.st_gid, stat.S_IMODE(before.st_mode)) == (OWNER, GROUP, mode),
                f'{label}: wrong owner, group, or mode')
        require(attributes(before)[:2] == BEFORE, f'{label}: wrong starting timestamps')
        start = time.time_ns()
        result = set_times(root, name, uid, times)
        end = time.time_ns()
        after = os.stat(name, dir_fd=root, follow_symlinks=False)
        require((after.st_dev, after.st_ino) == identity, f'{label}: file identity changed')
        require((after.st_mode, after.st_uid, after.st_gid, after.st_size) ==
                (before.st_mode, before.st_uid, before.st_gid, before.st_size), f'{label}: metadata changed')
        require(result == expected, f'{label}: return errno {result}, expected {expected}')
        actual_times = attributes(after)
        if expected:
            require(actual_times == attributes(before), f'{label}: refused request changed a timestamp')
        elif times is None:
            # The kernel's current timestamp may be sampled at the preceding tick.
            require(all(start - 1_000_000_000 <= t <= end for t in actual_times[:2]),
                    f'{label}: times outside current-time window: {actual_times[:2]}')
        else:
            require(actual_times[:2] == times, f'{label}: explicit times did not match')
        require(os.pread(fd, len(DATA) + 1, 0) == DATA, f'{label}: witness bytes changed')
        print(f'{label}: {errno.errorcode.get(result, "OK")}, timestamps and bytes checked', flush=True)
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source')
    parser.add_argument('mount', type=Path)
    args = parser.parse_args()
    mount = str(args.mount.resolve(strict=True))
    require(os.geteuid() == 0, 'test requires root to set independent file and caller identities')
    root = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
    try:
        require_mount('fuse', args.source, mount, root)
        for case in CASES:
            check(root, args.source, mount, *case)
    finally:
        os.close(root)


if __name__ == '__main__':
    main()
