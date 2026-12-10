#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import json
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description='Check read-only authority changes with a secondary Linux FUSE mount.')
parser.add_argument('binary', type=Path)
parser.add_argument('--expect-stale-mode', action='store_true', help='negative control on the old package')
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
MIB = 1 << 20
PAGE = 4096


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p


def mounted(path):
    return sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=8).returncode == 0


def sync_data(fd, data):
    assert os.pwrite(fd, data, 0) == len(data)
    os.fsync(fd)


def run(root, arm):
    pool = 'qarofs' + secrets.token_hex(4)
    parent = pool + '/parent'
    target = parent + '/child'
    property_target = parent if arm == 'inherited' else target
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(128 * MIB)
    members = ('--devices', member)
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *members)
    for name in (parent, target, pool + '/parentish'):
        ctl('filesystem', 'create', name, '--no-mount', *members)
    paths = [root / n for n in ('root', 'child', 'control')]
    for path in paths:
        path.mkdir()
    root_mnt, child, control = paths
    log = root / 'owner.log'

    def start():
        with log.open('wb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                              root_mnt, *members], env=env, stdout=out, stderr=sp.STDOUT)
        until = time.monotonic() + 15
        while time.monotonic() < until and owner.poll() is None:
            if mounted(root_mnt):
                return owner
            time.sleep(.025)
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=15)
        raise AssertionError(log.read_text())

    def set_access(name, value, refusal=False):
        p = ctl('filesystem', 'set', name, 'access.readonly=' + value,
                expected=1 if refusal else 0)
        if refusal:
            assert 'cannot change live' in p.stderr and 'unmount' in p.stderr, p

    def effective_access():
        value = json.loads(ctl('filesystem', 'get', target, 'access.readonly', '--json').stdout)
        assert value['ok'] and value['property'] == 'access.readonly', value
        return value['value']

    def mount_child():
        ctl('filesystem', 'mount', target, child)
        assert mounted(child)

    def unmount_child():
        ctl('filesystem', 'umount', target)
        assert not mounted(child)

    def export():
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted(root_mnt), log.read_text()

    def check_readonly(exact):
        assert path.read_bytes() == exact
        assert os.statvfs(child).f_flag & os.ST_RDONLY
        try:
            fd = os.open(path, os.O_RDWR)
        except OSError as error:
            assert error.errno == errno.EROFS, error
        else:
            os.close(fd)
            raise AssertionError('read-only filesystem allowed writable open')

    path = child / 'file'
    initial = b'A' * PAGE
    admitted = b'B' * PAGE
    owner = start()
    try:
        mount_child()
        assert not effective_access()
        # A distinct path with the same spelling prefix is not an ancestor.
        set_access(pool + '/parentish', 'on')
        ctl('filesystem', 'mount', pool + '/parentish', control)
        assert os.statvfs(control).f_flag & os.ST_RDONLY
        ctl('filesystem', 'umount', pool + '/parentish')
        with path.open('x+b', buffering=0) as f:
            sync_data(f.fileno(), initial)
            set_access(property_target, 'on', refusal=not args.expect_stale_mode)
            assert effective_access() is args.expect_stale_mode
            sync_data(f.fileno(), admitted)
        with path.open('r+b', buffering=0) as fresh:
            assert fresh.read() == admitted
        if args.expect_stale_mode:
            print('REPRODUCED-STALE-FUSE-AUTHORITY', arm, flush=True)
        unmount_child()
        set_access(property_target, 'on')
        mount_child()
        assert effective_access() is True
        check_readonly(admitted)
        if not args.expect_stale_mode:
            set_access(property_target, 'off', refusal=True)
            set_access(property_target, '-', refusal=True)
            assert effective_access() is True
            check_readonly(admitted)
        unmount_child()
        export()
        owner = start()
        mount_child()
        check_readonly(admitted)
        unmount_child()
        set_access(property_target, '-')
        mount_child()
        assert effective_access() is False
        with path.open('r+b', buffering=0) as f:
            sync_data(f.fileno(), initial)
        assert path.read_bytes() == initial
        unmount_child()
        export()
        if not args.expect_stale_mode:
            print('SECONDARY-FUSE-AUTHORITY-PASS', arm, flush=True)
    finally:
        if owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        for path in reversed(paths):
            if mounted(path):
                sp.run(['umount', path], check=True, timeout=10)


for arm in ('local', 'inherited'):
    with tempfile.TemporaryDirectory(prefix='tidefs-secondary-access-') as scratch:
        run(Path(scratch), arm)
