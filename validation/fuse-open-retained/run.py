#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check reopen of a retained inode using the regular Linux FUSE carrier."""
import argparse
import errno
import os
import signal
import subprocess as sp
import tempfile
import time
from pathlib import Path


def run(cli, scratch, profile):
    with tempfile.TemporaryDirectory(prefix='open-retained-', dir=scratch) as path:
        exercise(cli, Path(path), profile)


def exercise(cli, case, profile):
    mount = case / 'mnt'
    mount.mkdir()
    image = case / 'member.img'
    with image.open('xb') as f:
        f.truncate(128 << 20)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    pool = 'reopen' + case.name.removeprefix('open-retained-').replace('-', '')
    owner = None
    loop = None

    def ctl(*args):
        return sp.run([cli, *args], env=env, check=True, timeout=30)

    def start(phase, readonly=False):
        nonlocal owner
        with (case / f'{phase}.log').open('xb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--exit-on-unmount',
                              '--mountpoint', mount, '--coherency', profile, '--devices', loop,
                              *(['--read-only'] if readonly else [])], env=env,
                             stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        until = time.monotonic() + 20
        while time.monotonic() < until and owner.poll() is None:
            if os.path.ismount(mount):
                fstype, opts = sp.check_output(['findmnt', '-rn', '-M', mount, '-o',
                                               'FSTYPE,OPTIONS'], text=True, timeout=5).split()
                assert fstype == 'fuse' and ('ro' if readonly else 'rw') in opts.split(',')
                ready = sp.run([cli, 'pool', 'status', pool], env=env, timeout=5,
                               stdout=sp.DEVNULL, stderr=sp.DEVNULL)
                if ready.returncode == 0:
                    assert mount.stat().st_ino == 1
                    return
            time.sleep(.05)
        raise AssertionError((phase, owner.poll(), 'not ready'))

    def mounted():
        return sp.run(['findmnt', '-C', '-rn', '-M', mount], timeout=5,
                      stdout=sp.DEVNULL, stderr=sp.DEVNULL).returncode == 0

    def sync_dir():
        fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def close(fd):
        try:
            os.close(fd)
        except OSError as exc:
            if owner is None or owner.returncode != -signal.SIGKILL or exc.errno != errno.ENOTCONN:
                raise

    expected = {}
    retained = []
    try:
        loop = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=8).strip()
        sp.run(['udevadm', 'settle'], check=True, timeout=10)
        ctl('pool', 'create', pool, '--no-mount', '--devices', loop)
        start('live')
        for method in ('unlink', 'replace'):
            name = mount / method
            replacement = mount / f'{method}-next'
            old_data = method.encode() * 2048
            new_data = b'untouched:' + old_data[::-1]
            old = os.open(name, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
            retained.append(old)
            assert os.write(old, old_data) == len(old_data)
            os.fsync(old)
            ino = os.fstat(old).st_ino
            if method == 'unlink':
                os.unlink(name)
            else:
                replacement.write_bytes(new_data)
                os.replace(replacement, name)
            if method == 'unlink':
                name.write_bytes(new_data)
            with name.open('rb') as guard:
                os.fsync(guard.fileno())
                guard_ino = os.fstat(guard.fileno()).st_ino
            sync_dir()
            assert ino != guard_ino and os.fstat(old).st_nlink == 0
            expected[name] = (guard_ino, new_data)
            fdlink = f'/proc/self/fd/{old}'
            print(f'{profile} {method}: retained inode {ino}; named inode {guard_ino}', flush=True)
            with open(fdlink, 'rb', buffering=0) as reopened:
                assert os.fstat(reopened.fileno()).st_ino == ino
                assert reopened.read() == old_data
            trunc = os.open(fdlink, os.O_RDWR | os.O_TRUNC)
            retained.append(trunc)
            assert os.fstat(trunc).st_ino == ino
            size = os.fstat(old).st_size
            first = os.pread(old, 1, 0)
            assert (size, first) == (0, b''), (profile, method, size, first)
            assert os.write(trunc, b'orphan only') == 11
            os.fdatasync(trunc)
            assert os.pread(old, 12, 0) == b'orphan only'
            assert os.fstat(old).st_size == 11
            assert name.stat().st_ino == guard_ino and name.read_bytes() == new_data
            print(f'{profile} {method}: reopened and synced only the retained inode', flush=True)
        owner.kill()
        assert owner.wait(timeout=12) == -signal.SIGKILL
        while retained:
            close(retained.pop())
        sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
        start('cold', readonly=True)
        assert set(mount.iterdir()) == set(expected)
        for name, (ino, data) in expected.items():
            assert name.stat().st_ino == ino and name.read_bytes() == data
        # A normal live named open still obeys the read-only mount's gate.
        try:
            fd = os.open(name, os.O_WRONLY | os.O_TRUNC)
        except OSError as exc:
            assert exc.errno == errno.EROFS, exc
        else:
            os.close(fd)
            raise AssertionError('read-only mount accepted O_TRUNC')
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=12) == 0 and not os.path.ismount(mount)
        print(f'FUSE-RETAINED-OPEN-RECOVERY-PASS {profile}', flush=True)
    except BaseException:
        for log in sorted(case.glob('*.log')):
            print(log.name, log.read_text()[-4096:], flush=True)
        raise
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=12)
        while retained:
            close(retained.pop())
        if mounted():
            sp.run(['fusermount3', '-u', mount], check=True, timeout=8)
        if loop is not None:
            sp.run(['losetup', '-d', loop], check=True, timeout=8)


if __name__ == '__main__':
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('tidefsctl', type=Path)
    args.add_argument('scratch', type=Path)
    args.add_argument('profile', choices=('strict', 'writeback'))
    ns = args.parse_args()
    if not __debug__:
        args.error('assertions must be enabled')
    run(ns.tidefsctl.resolve(strict=True), ns.scratch.resolve(strict=True), ns.profile)
