#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run one pinned generic/009 xfs_io command and observe EOF on its file."""
import os
import stat
import subprocess
import sys

from mount_witness import MountUnavailable, receipt, require_mount


class FixtureUnavailable(ValueError):
    pass


def capture(note, fs, source, target, tool, *args):
    path = args[-1]
    if '-f' not in args[:-1] or os.path.dirname(path) != target:
        raise ValueError('unexpected generic/009 invocation')
    directory = os.open(target, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        require_mount(fs, source, target, directory)
        # -f creates if missing, without truncating retained cases. Keep the
        # named link for upstream checksum/diff; never redirect those reads.
        name = os.path.basename(path)
        fd = os.open(name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o666, dir_fd=directory)
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                raise FixtureUnavailable('not a regular test file')
            with open(note, 'w') as obs:
                receipt(fs, source, target, fd=fd, out=obs)
                rc = subprocess.run([tool, *args[:-1], '/proc/self/fd/0'], stdin=fd).returncode
                if rc: return 1
                held = os.fstat(fd)
                try:
                    named = os.stat(name, dir_fd=directory, follow_symlinks=False)
                    named_dir = os.lstat(target)
                except FileNotFoundError as err:
                    raise FixtureUnavailable('fixture disappeared during xfs_io') from err
                if not (os.path.samestat(held, named) and os.path.samestat(os.fstat(directory), named_dir)):
                    raise FixtureUnavailable('fixture name changed during xfs_io')
                print('end', held.st_size, file=obs)
        finally:
            os.close(fd)
    finally:
        os.close(directory)
    return 0


if __name__ == '__main__':
    try:
        sys.exit(capture(*sys.argv[1:]))
    except (FixtureUnavailable, MountUnavailable) as err:
        # Do not put an observer diagnostic into the golden workload output.
        # The row logs the reason separately and stops before its next operation.
        with open(sys.argv[1], 'w') as obs:
            print(f'FIEMAP fixture unavailable: {err}', file=obs)
        sys.exit(77)
    except (OSError, ValueError) as err:
        sys.exit(f'extentmap capture: {err}')
