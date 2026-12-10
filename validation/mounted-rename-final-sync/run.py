#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the post-commit rename barrier on an installed Linux FUSE owner."""

import argparse
import errno
from pathlib import Path
import os
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('scratch', type=Path, help='existing private scratch directory on the QA host')
parser.add_argument('--unfenced-reference', action='store_true', help='require the old behavior instead')
args = parser.parse_args()
ctl = args.binary.resolve(strict=True)
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')

# Use the shipped binary, without a test feature or any Rust changes. Refuse an
# ambiguous or stripped symbol table rather than guessing a sync call number.
patterns = ('VfsLocalFileSystem$u20$as$u20$tidefs_vfs_engine..VfsEngine$GT$6rename17h',
            '4pool4Pool8sync_all17h', 'PoolDatasetOwner15do_commit_inner17h',
            'PoolDatasetOwner33renameat2_with_retained_overwrite17h')
symbols = [line.split() for line in sp.check_output(['nm', '-S', '-n', ctl], text=True, timeout=10).splitlines()]
ranges = []
for pat in patterns:
    (match,) = [row for row in symbols if len(row) == 4 and row[2] in ('T', 't') and pat in row[3]]
    ranges.append(':'.join(match[:2]))

work = Path(tempfile.mkdtemp(prefix='tidefs-rename-sync.', dir=args.scratch.resolve(strict=True)))
print('fixture:', work, flush=True)
so = work / 'final-sync.so'
sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
        '-o', so, Path(__file__).with_name('final-sync.c'), '-ldl'], check=True, timeout=30)


class Mirror:
    def __init__(self, path):
        self.path = path
        self.mountpoint = path / 'mount'
        self.name = 'rename' + path.parent.name.rsplit('.', 1)[-1] + path.name
        self.dev = 'tidefs-' + self.name
        self.env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='45' * 32)
        self.owner = None
        self.members = []
        path.mkdir()
        self.mountpoint.mkdir()

    def cli(self, *args):
        return sp.check_output([ctl, *args], env=self.env, text=True, timeout=60)

    def create(self):
        for i in range(2):
            image = self.path / f'member{i}.img'
            with image.open('xb') as f:
                os.posix_fallocate(f.fileno(), 0, 1 << 30)
            loop = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=20).strip()
            self.members.append((image, loop))
        sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=15)
        self.cli('pool', 'create', '--no-mount', self.name, '--devices',
                 *(loop for _, loop in self.members), '--redundancy', 'replicated=2')

    def mount_source(self):
        return sp.run(['findmnt', '-rn', '-M', self.mountpoint, '-o', 'SOURCE,FSTYPE'],
                      text=True, capture_output=True, timeout=5).stdout.strip()

    def mount(self, stage, preload=None, readonly=False):
        assert self.owner is None and not self.mount_source()
        cmd = [ctl, 'pool', 'import', self.name, '--foreground', '--exit-on-unmount',
               '--mountpoint', self.mountpoint, '--devices',
               *(loop for _, loop in self.members), '--fs-name', self.dev, '--coherency', 'writeback',
               '--writeback-cache', '--options', 'noatime,dev,allow_other']
        if readonly:
            cmd.append('--read-only')
        log = self.path / f'{stage}.log'
        with log.open('xb') as f:
            self.owner = sp.Popen(cmd, env=self.env | (preload or {}), stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and self.owner.poll() is None:
            if self.mount_source() == f'{self.dev} fuse':
                return
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def unmount(self):
        source = self.mount_source()
        if source:
            assert source == f'{self.dev} fuse', source
            sp.run(['umount', '--', self.mountpoint], check=True, timeout=20)
        assert not self.mount_source()

    def cut(self):
        assert self.owner.poll() is None
        self.owner.kill()
        assert self.owner.wait(timeout=12) == -9
        self.owner = None
        self.unmount()

    def close(self):
        self.cli('pool', 'export', self.name, '--devices', *(loop for _, loop in self.members))
        assert self.owner.wait(timeout=15) == 0 and not self.mount_source()
        self.owner = None

    def cleanup(self):
        if self.owner is not None and self.owner.poll() is None:
            self.owner.kill()
            self.owner.wait(timeout=12)
        self.unmount()
        for image, loop in self.members:
            mapped = sp.check_output(['losetup', '-j', image], text=True, timeout=5)
            assert mapped.startswith(loop + ':'), mapped
            sp.run(['losetup', '-d', loop], check=True, timeout=15)
            assert not sp.check_output(['losetup', '-j', image], text=True, timeout=5)
            image.unlink()


def require_eio(op, *args):
    try:
        op(*args)
    except OSError as err:
        assert err.errno == errno.EIO, err
        return
    raise AssertionError(f'{op.__name__} incorrectly acknowledged')


def run(case, fault):
    case.create()
    marker = case.path / 'injected'
    marker.touch(exist_ok=False)
    preload = {'LD_PRELOAD': str(so), 'TIDEFS_TEST_MEMBER': case.members[0][1],
               'TIDEFS_TEST_MARKER': str(marker), 'TIDEFS_TEST_SYMBOLS': ','.join(ranges)} if fault else None
    case.mount('original', preload)
    m = case.mountpoint
    left, right = b'first durable payload\n', b'second durable payload\n'
    for name, body in [('left', left), ('right', right)]:
        with (m / name).open('xb') as f:
            f.write(body)
            f.flush()
            os.fsync(f.fileno())
    inodes = [(m / name).stat().st_ino for name in ('left', 'right')]
    dirfd = os.open(m, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(dirfd)
        if fault:
            require_eio(os.rename, m / 'left', m / 'committed')
            assert marker.read_text() == 'INJECTED-RENAME-FINAL-MEMBER-EIO\n'
            if args.unfenced_reference:
                os.fsync(dirfd)
                os.rename(m / 'right', m / 'advanced')
            else:
                require_eio(os.fsync, dirfd)
                require_eio(os.rename, m / 'right', m / 'advanced')
        else:
            os.rename(m / 'left', m / 'committed')
    finally:
        os.close(dirfd)
    case.cut()  # No later directory sync or graceful close can make the rename durable.
    case.mount('reopened', readonly=True)
    second = 'advanced' if fault and args.unfenced_reference else 'right'
    assert sorted(p.name for p in m.iterdir()) == sorted(('committed', second))
    for name, body, ino in [('committed', left, inodes[0]), (second, right, inodes[1])]:
        assert (m / name).stat().st_ino == ino
        assert (m / name).read_bytes() == body
    case.close()
    print(('unfenced control' if args.unfenced_reference else 'fenced') if fault else 'acknowledged',
          'rename and exact cold readback: PASS', flush=True)


for label, fault in [('fault', True), ('success', False)]:
    case = Mirror(work / label)
    try:
        run(case, fault)
    finally:
        case.cleanup()
print('MOUNTED-RENAME-FINAL-SYNC-PASS')
