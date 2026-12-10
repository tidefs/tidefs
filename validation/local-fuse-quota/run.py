#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import os
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path

parser = argparse.ArgumentParser(description='Distinguish dataset quota from physical capacity on Linux FUSE.')
parser.add_argument('binary', type=Path)
parser.add_argument('--expect-collapsed', action='store_true', help='negative control on the old package')
args = parser.parse_args()
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
MIB = 1 << 20
PAGE = 4096
LIMIT = MIB


def ctl(*args):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, p
    return p.stdout


def mounted(path):
    return sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=8).returncode == 0


def extend(fd, offset, want, reason):
    try:
        count = os.pwrite(fd, b'Z' * PAGE, offset)
    except OSError as e:
        assert e.errno == want, (reason, offset, e)
    else:
        raise AssertionError((reason, offset, 'unexpected write success', count))
    print(reason, errno.errorcode[want], flush=True)


def run(root):
    pool = 'qquota' + secrets.token_hex(4)
    target = pool + '/limited'
    member = root / 'member'
    with member.open('xb') as f:
        f.truncate(128 * MIB)
    members = ('--devices', member)
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *members)
    ctl('filesystem', 'create', target, '--no-mount', '--property', f'space.quota={LIMIT}', *members)
    paths = [root / n for n in ('root', 'limited')]
    for path in paths:
        path.mkdir()
    root_mnt, limited = paths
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

    def export(owner):
        ctl('filesystem', 'umount', target)
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted(root_mnt)

    expected = errno.ENOSPC if args.expect_collapsed else errno.EDQUOT
    owner = start()
    try:
        ctl('filesystem', 'mount', target, limited)
        ctl('filesystem', 'get', target, 'space.quota')
        data = hashlib.shake_256(b'tidefs quota acceptance bytes').digest(PAGE)
        path = limited / 'file'
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        try:
            assert os.pwrite(fd, data, 0) == PAGE
            os.fsync(fd)
            fs = os.statvfs(root_mnt)
            assert fs.f_bavail * fs.f_frsize > 8 * LIMIT
            assert os.statvfs(limited).f_bavail < fs.f_bavail
            try:
                os.posix_fallocate(fd, 0, 2 * LIMIT)
            except OSError as e:
                assert e.errno == expected, ('quota preallocation', e)
            else:
                raise AssertionError('preallocation exceeded dataset quota')
            assert os.fstat(fd).st_size == PAGE
            print('QUOTA-RESERVATION', errno.errorcode[expected], flush=True)
            # Fill with allocated bytes, not sparse logical EOF. A large
            # refusal may leave room for a page. Count every returned prefix.
            used = PAGE
            for stride in (32 * PAGE, PAGE):
                chunk = hashlib.shake_256(b'tidefs quota data chunk').digest(stride)
                while used < 2 * LIMIT:
                    try:
                        count = os.pwrite(fd, chunk, used)
                    except OSError as e:
                        assert e.errno == expected, ('quota write', used, e)
                        break
                    assert 0 < count <= stride
                    used += count
                else:
                    raise AssertionError('configured quota did not stop growth')
            extend(fd, used, expected, 'QUOTA-WRITE')
            assert os.pread(fd, PAGE, 0) == data
            os.fsync(fd)
            original = path.read_bytes()
            assert len(original) == used and original[:PAGE] == data and b'Z' * PAGE not in original
        finally:
            os.close(fd)
        export(owner)
        owner = start()
        ctl('filesystem', 'mount', target, limited)
        fd = os.open(path, os.O_RDWR)
        try:
            assert path.read_bytes() == original
            extend(fd, used, expected, 'COLD-QUOTA-WRITE')
            assert path.read_bytes() == original
        finally:
            os.close(fd)
        # Same mounted owner/device, unlimited sibling: exhausting admission with
        # one oversized reservation cannot be mistaken for a logical limit.
        with (root_mnt / 'space').open('xb') as unlimited:
            try:
                os.posix_fallocate(unlimited.fileno(), 0, 256 * MIB)
            except OSError as e:
                assert e.errno == errno.ENOSPC, ('physical capacity', e)
            else:
                raise AssertionError('reservation exceeded physical Pool capacity')
            assert os.fstat(unlimited.fileno()).st_size == 0
        print('UNLIMITED-POOL-RESERVATION ENOSPC', flush=True)
        export(owner)
    finally:
        if owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        for path in reversed(paths):
            if mounted(path):
                sp.run(['umount', path], check=True, timeout=10)


with tempfile.TemporaryDirectory(prefix='tidefs-local-quota-') as scratch:
    run(Path(scratch))
print('REPRODUCED-QUOTA-ERRNO-COLLAPSE' if args.expect_collapsed else 'QUOTA-ERRNO-PASS', flush=True)
