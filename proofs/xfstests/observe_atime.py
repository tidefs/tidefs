#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Collect one generic/003 stat and its scratch mount policy on Linux."""
import os
from pathlib import Path
import stat
import subprocess
import sys

from mount_witness import mount_id, mount_options


def read_only(options):
    if ('ro' in options) == ('rw' in options):
        raise ValueError('missing or contradictory ro/rw flags')
    return 'ro' in options


def mount_phase(lines, mount_id, fs, source, target):
    options, super_opts = mount_options(lines, mount_id, fs, source, target)
    mount_ro, super_ro = read_only(options), read_only(super_opts)
    rel, nodir, no = (flag in options for flag in ('relatime', 'nodiratime', 'noatime'))
    if mount_ro or super_ro:
        if no and not (rel or nodir or 'strictatime' in options):
            return 'no-ro'
        if not (rel or nodir or no):
            return 'strict-ro'
    elif not (no and rel):
        return 'no-rw' if no else 'nodi-rw' if nodir else 'rel-rw' if rel else 'strict-rw'
    raise ValueError('unexpected scratch mount flags')


def observe(fs, source, target, path):
    relative = Path(path).relative_to(target).as_posix()
    # O_PATH does not open a FUSE file for data I/O. Use the same descriptor
    # in fdinfo and GNU stat, even if a pathname is replaced or overmounted.
    fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
    try:
        mid = mount_id(fd)
        with open('/proc/self/mountinfo') as mounts:
            phase = mount_phase(mounts, mid, fs, source, target)
        mode, stamps = subprocess.check_output(
            ['stat', '-L', '--printf=%f\\t%x;%y;%z', '--', f'/proc/self/fd/{fd}'],
            env=dict(os.environ, LC_ALL='C', TZ='UTC0'), pass_fds=(fd,), text=True,
        ).split('\t')
        expected = stat.S_ISDIR if relative == 'dir2' else stat.S_ISREG
        if not expected(int(mode, 16)):
            raise ValueError('unexpected stat object type')
        print(fs, source, phase, relative, stamps, sep='\t')
    finally:
        os.close(fd)


if __name__ == '__main__':
    try:
        observe(*sys.argv[1:])
    except (OSError, ValueError, subprocess.SubprocessError) as err:
        sys.exit(f'generic/003: {err}')
