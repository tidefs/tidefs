# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Bounded by the caller. Exit 0: success; 2: refused; 3: absent; 4: verified row mismatch."""
import errno
import os
import re
import stat
import subprocess
import sys

from mount_witness import mount_id


def inspect(table, target, device, number, visible, opened_number):
    """Use kernel-escaped paths; the two guest targets and device names are plain ASCII."""
    by_id = {}
    exact = []
    if not table.endswith('\n'):
        raise ValueError('incomplete mountinfo')
    for line in table.splitlines():
        left, right = line.split(' - ', 1)
        fields, fs = left.split(), right.split()
        if (len(fields) < 6 or len(fs) != 3 or not fields[0].isdigit() or not fields[1].isdigit() or
                not fields[3].startswith('/') or not fields[4].startswith('/') or
                not re.fullmatch(r'[0-9]+:[0-9]+', fields[2]) or fields[0] in by_id):
            raise ValueError('malformed mountinfo')
        mid, devno, root, path = fields[0], fields[2], fields[3], fields[4]
        by_id[mid] = (devno, path)
        if path.startswith(target + '/'):
            raise ValueError(f'nested mount under {target}: {path}')
        if path == target:
            if (devno, root, fs[0], fs[1]) != (number, '/', 'tidefs', device):
                raise ValueError(f'foreign mount at {target}: {line}')
            exact.append(mid)
        elif devno == number or fs[1] == device:
            raise ValueError(f'{device} also mounted at {path}')
    if visible not in by_id or by_id[visible][0] != opened_number:
        raise ValueError('opened directory absent from mount table')
    if exact == [visible] and opened_number == number:
        return True
    enclosing = by_id[visible][1].rstrip('/') + '/'
    if not exact and target.startswith(enclosing) and opened_number != number:
        return False
    raise ValueError(f'stacked, hidden, or changed mount at {target}')


DIR = os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW


def empty_tree(fd, owner):
    if mount_id(fd) != owner:
        raise ValueError('mount changed during directory cleanup')
    for name in os.listdir(fd):
        try:
            child = os.open(name, DIR, dir_fd=fd)
        except OSError as exc:
            if exc.errno not in (errno.ENOTDIR, errno.ELOOP):
                raise
            os.unlink(name, dir_fd=fd)  # unlink the entry, never follow a symlink
        else:
            try:
                empty_tree(child, owner)
            finally:
                os.close(child)
            os.rmdir(name, dir_fd=fd)


def directory_mount(fd, target, device, devno):
    def number(n):
        return f'{os.major(n)}:{os.minor(n)}'
    mid = mount_id(fd)
    with open('/proc/self/mountinfo') as stream:
        owned = inspect(stream.read(), target, device, number(devno), mid, number(os.fstat(fd).st_dev))
    return mid, owned


def main(action, target, device, program=None):
    if target not in ('/mnt/tidefs', '/mnt/tidefs-scratch'):
        raise ValueError('unexpected guest path')
    if (action == 'run') != (program is not None):
        raise ValueError('expected one program for run only')
    d = os.stat(device)
    if not stat.S_ISBLK(d.st_mode):
        raise ValueError(f'{device} is not a block device')
    fd = os.open(target, DIR)
    try:
        mid, owned = directory_mount(fd, target, device, d.st_rdev)
        if action == 'vacant':
            if owned:
                raise ValueError(f'{target} is already mounted')
            return 0
        if not owned:
            if action == 'probe':
                return 3
            raise ValueError(f'{target} is not mounted')
        if action == 'run':
            # Inherit the inspected directory, not the name. The guest timeout
            # covers this process group, including the probe and the recheck.
            rc = subprocess.run([program, str(fd), device], pass_fds=(fd,)).returncode
            if rc not in (0, 1):
                print(f'pool probe returned {rc}; no verdict', file=sys.stderr)
                return 2
            named = os.open(target, DIR)
            try:
                if (directory_mount(named, target, device, d.st_rdev) != (mid, True) or
                        not os.path.samestat(os.fstat(named), os.fstat(fd))):
                    raise ValueError('test mount changed during pool probe')
            finally:
                os.close(named)
            # Only this explicit exit can turn a child mismatch into a guest
            # product failure. An interpreter or guard failure must not do so.
            return 4 if rc == 1 else 0
        if action == 'chmod':
            os.fchmod(fd, 0o777)
        elif action == 'empty':
            empty_tree(fd, mid)
            if os.listdir(fd):
                raise ValueError('directory not empty after cleanup')
        elif action != 'probe':
            raise ValueError('unexpected action')
        print(f'{target}: tidefs {device} mount ID {mid}')
        return 0
    finally:
        os.close(fd)


if __name__ == '__main__':
    try:
        sys.exit(main(*sys.argv[1:]))
    except (OSError, ValueError, RecursionError) as exc:
        print(f'pool mount guard: {exc}', file=sys.stderr)
        sys.exit(2)
