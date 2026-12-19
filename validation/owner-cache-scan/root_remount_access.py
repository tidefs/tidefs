#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify Linux FUSE root access options across carrier replacement."""
import argparse
import errno
from pathlib import Path
import os
import stat
import subprocess as sp
import sys
import tempfile

from cache_lifecycle import scan, unmount

DEVICE = os.makedev(1, 3)
WITNESS = b'same Pool root after mount replacement\n'


def seed(path):
    with (path / 'public').open('xb') as f:
        f.write(WITNESS)
        os.fchmod(f.fileno(), 0o644)
        f.flush()
        os.fsync(f.fileno())
    os.mknod(path / 'null', stat.S_IFCHR | 0o666, DEVICE)
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def observe(path, read_only):
    opts = set(sp.check_output(['findmnt', '-rn', '-M', path, '-o', 'OPTIONS'],
                               text=True, timeout=5).strip().split(','))
    assert ('ro' if read_only else 'rw') in opts, (path, opts)
    assert (path / 'public').read_bytes() == WITNESS
    node = path / 'null'
    metadata = node.lstat()
    assert stat.S_ISCHR(metadata.st_mode) and metadata.st_rdev == DEVICE, metadata
    try:
        fd = os.open(node, os.O_RDWR)
    except OSError as err:
        assert err.errno in (errno.EACCES, errno.EPERM), err
        dev = False
    else:
        try:
            assert os.write(fd, WITNESS) == len(WITNESS) and os.read(fd, 1) == b''
        finally:
            os.close(fd)
        dev = True
    code = '''import errno,os
assert os.geteuid() == 65534 and os.getgroups() == []
try:
    with open('public','rb') as f:
        print(f.read().hex())
except OSError as err:
    assert err.errno in (errno.EACCES, errno.EPERM), err
    print('denied')
'''
    # Enter the test mount before dropping privileges, so ancestor permissions
    # on private QA storage don't mask the FUSE connection's access policy.
    other = sp.check_output([sys.executable, '-I', '-c', code], cwd=path, user=65534,
                            group=65534, extra_groups=[], text=True, timeout=5).strip()
    assert other in ('denied', WITNESS.hex()), other
    allow_other = other != 'denied'
    assert (dev, allow_other) == ('nodev' not in opts, 'allow_other' in opts), opts
    if read_only:
        try:
            fd = os.open(path / 'not-created', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        except OSError as err:
            assert err.errno == errno.EROFS, err
        else:
            os.close(fd)
            raise AssertionError('read-only replacement accepted ordinary creation')
    return dev, allow_other


def run(cli, scratch, reference):
    scan.require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='root-access-', dir=scratch) as root:
        for options, enabled in [('noatime,dev,allow_other', True), ('noatime', False)]:
            pool = scan.Pool(cli, Path(root) / ('explicit' if enabled else 'default'), b'r')
            try:
                with pool.member.open('xb') as f:
                    f.truncate(256 << 20)
                pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount',
                         '--devices', pool.member)
                pool.mount('initial', '--options', options)
                seed(pool.mnt)
                expected = enabled, enabled
                identity = pool.status()['pool_uuid']
                pid = pool.owner.pid
                initial = observe(pool.mnt, False)
                print(f'{options}: initial dev,allow_other={initial}', flush=True)
                assert initial == expected, (options, initial, expected)
                pool.ctl('filesystem', 'create', f'{pool.name}/child', '--no-mount')
                child = pool.row / 'child'
                child.mkdir()
                for read_only in (True, False):
                    unmount(pool, pool.name)
                    pool.ctl('fs', 'mount', pool.name, pool.mnt, *(['--read-only'] if read_only else []))
                    assert pool.owner.pid == pid and pool.owner.poll() is None
                    assert pool.status()['pool_uuid'] == identity
                    got = observe(pool.mnt, read_only)
                    print(f'{options}: replacement read-only={read_only} dev,allow_other={got}', flush=True)
                    wanted = (False, False) if reference else expected
                    assert got == wanted, (options, read_only, got, wanted)
                pool.ctl('fs', 'mount', f'{pool.name}/child', child)
                seed(child)
                assert observe(child, False) == (False, False)
                print(f'{options}: named attachment remains restricted', flush=True)
                pool.export()
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', action='store_true', help='require the old access option loss')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
