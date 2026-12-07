#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Bind observations on an open descriptor to an exact Linux guest mount."""
import re
import sys


def mount_id(fd):
    with open(f'/proc/self/fdinfo/{fd}') as info:
        ids = re.findall(r'^mnt_id:\s*([0-9]+)$', info.read(), re.M)
    if len(ids) != 1:
        raise ValueError('missing or ambiguous descriptor mount ID')
    return ids[0]


def mount_options(lines, mid, fs, source, target):
    # The validation guests use unescaped source labels and mountpoints.
    matches = [line.split() for line in lines if line.startswith(mid + ' ')]
    if len(matches) != 1:
        raise ValueError('descriptor has no unique mountinfo entry')
    fields = matches[0]
    split = fields.index('-', 6)
    if fields[3:5] != ['/', target] or fields[split+1:-1] != [fs, source]:
        raise ValueError('descriptor is not on the configured mount')
    return fields[5].split(','), fields[-1].split(',')


class MountUnavailable(ValueError):
    """The descriptor cannot be attributed to the requested mount."""


def require_mount(fs, source, target, fd):
    try:
        mid = mount_id(fd)
        with open('/proc/self/mountinfo') as table:
            mount_options(table, mid, fs, source, target)
    except (OSError, ValueError) as err:
        raise MountUnavailable(str(err)) from err


def receipt(fs, source, target, *, fd=0, out=None):
    require_mount(fs, source, target, fd)
    print('mount', fs, source, target, sep='\t', file=out)


if __name__ == '__main__':
    try:
        receipt(*sys.argv[1:])
    except (OSError, ValueError) as err:
        sys.exit(f'mount witness: {err}')
