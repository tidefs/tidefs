#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise whole-file copy sealing on an installed Linux FUSE owner."""

import argparse
import errno
from pathlib import Path
import os
import struct
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('scratch', type=Path, help='existing private scratch directory on the QA host')
parser.add_argument('--serial-reference', action='store_true', help='require the reference to bypass the batched copy barrier')
args = parser.parse_args()
ctl = args.binary.resolve(strict=True)
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')

# Use the shipped binary, without a test feature or any Rust changes. Refuse an
# ambiguous or stripped symbol table rather than guessing a sync call number.
patterns = ('VfsLocalFileSystem27try_reflink_whole_file_copy17h',
            '4pool4Pool25sync_prepublication_batch17h',
            '4pool4Pool38put_prepublication_batch_and_dependent17h')
symbols = [line.split() for line in sp.check_output(['nm', '-S', '-n', ctl], text=True, timeout=10).splitlines()]
ranges = []
for pat in patterns:
    (match,) = [row for row in symbols if len(row) == 4 and row[2] in ('T', 't') and pat in row[3]]
    ranges.append(':'.join(match[:2]))
if not args.serial_reference:
    (encoder,) = [row for row in symbols if len(row) == 4 and row[2] == 'T'
                  and '8encoding20encode_content_chunk17h' in row[3]]

work = Path(tempfile.mkdtemp(prefix='tidefs-copy-sync.', dir=args.scratch.resolve(strict=True)))
print('fixture:', work, flush=True)
so = work / 'copy-sync.so'
sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
        '-o', so, Path(__file__).with_name('copy-sync.c'), '-ldl'], check=True, timeout=30)
cost_so = work / 'chunk-cost.so'
if not args.serial_reference:
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fno-builtin',
            '-fPIC', '-shared', '-o', cost_so,
            Path(__file__).with_name('chunk-cost.c'), '-ldl'], check=True, timeout=30)


class Mirror:
    def __init__(self, path):
        self.path = path
        self.mountpoint = path / 'mount'
        self.name = 'clone' + path.parent.name.rsplit('.', 1)[-1] + path.name
        self.dev = 'tidefs-' + self.name
        self.env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='45' * 32,
                        TIDEFS_CONTENT_CHUNK_SIZE=str(chunk))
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


def close_after_owner_check(case, fd):
    try:
        os.close(fd)
    except OSError as err:
        if case.owner is not None or err.errno not in (errno.ENOTCONN, errno.EIO):
            raise


def check_image(root, identities, expected):
    assert sorted(p.name for p in root.iterdir()) == ['dst', 'source']
    for name in ('source', 'dst'):
        item = root / name
        assert item.stat().st_ino == identities[name], name
        body = expected[name]
        assert item.read_bytes() == body, name
        if not body:
            continue
        fd = os.open(item, os.O_RDONLY)
        try:
            for pos, what, want in [(0, os.SEEK_HOLE, chunk),
                                    (chunk, os.SEEK_DATA, 2 * chunk),
                                    (2 * chunk, os.SEEK_HOLE, 3 * chunk)]:
                assert os.lseek(fd, pos, what) == want, (name, pos, what, want)
            try:
                os.lseek(fd, 3 * chunk, os.SEEK_DATA)
            except OSError as err:
                assert err.errno == errno.ENXIO, err
            else:
                raise AssertionError(f'{name}: trailing hole became data')
        finally:
            os.close(fd)


def run(case, fault):
    case.create()
    marker = case.path / 'injected'
    marker.touch(exist_ok=False)
    preload = {'LD_PRELOAD': str(so), 'TIDEFS_TEST_MEMBER': case.members[0][1],
               'TIDEFS_TEST_MARKER': str(marker), 'TIDEFS_TEST_SYMBOLS': ','.join(ranges)} if fault else None
    cost = case.path / 'encoding-events.bin' if not fault and not args.serial_reference else None
    if cost is not None:
        preload = {'LD_PRELOAD': str(cost_so), 'TIDEFS_TEST_COST_LOG': str(cost),
                   'TIDEFS_TEST_ENCODING_RANGE': ':'.join(encoder[:2])}
    case.mount('original', preload)
    m = case.mountpoint
    left = bytes(range(251)) * (chunk // 251 + 1)
    right = bytes(range(252, 1, -1)) * (chunk // 251 + 1)
    total = 3 * chunk + 37
    content = left[:chunk] + bytes(chunk) + right[:chunk] + bytes(37)
    fds = []
    cost_rows = None
    try:
        for name in ('source', 'dst'):
            fds.append(os.open(m / name, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o640))
        src, dst = fds
        assert os.pwrite(src, left[:chunk], 0) == chunk
        assert os.pwrite(src, right[:chunk], 2 * chunk) == chunk
        os.ftruncate(src, total)
        for fd in fds:
            os.fsync(fd)
        directory = os.open(m, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        identities = dict(zip(('source', 'dst'), (os.fstat(fd).st_ino for fd in fds)))
        assert identities['source'] != identities['dst']
        refused = fault and not args.serial_reference
        if refused:
            require_eio(os.copy_file_range, src, dst, total)
            assert marker.read_text() == 'INJECTED-COPY-SEAL-MEMBER-EIO\n'
            assert os.fstat(dst).st_size == 0
        else:
            # Count only the copy syscall, not source writes or destination fsync.
            offset = cost.stat().st_size if cost is not None else None
            assert os.copy_file_range(src, dst, total) == total
            if cost is not None:
                with cost.open('rb') as log:
                    log.seek(offset)
                    cost_rows = list(struct.iter_unpack('=3Q', log.read()))
            os.fsync(dst)
            assert marker.read_text() == ''
        case.cut()  # Keep the writer descriptors open; do not send a later flush.
    finally:
        for fd in fds:
            close_after_owner_check(case, fd)
    case.unmount()
    case.mount('reopened', readonly=True)
    check_image(m, identities, {'source': content, 'dst': b'' if refused else content})
    case.close()
    print(('failed copy preserved destination' if refused else 'acknowledged copy retained exact sparse data') + ': PASS', flush=True)
    if cost_rows is not None:
        assert all(op in b'CARZ' for op, _, _ in cost_rows), cost_rows
        copied = [size for op, _, size in cost_rows if op == ord('C')]
        allocated = [size for op, _, size in cost_rows if op in b'ARZ']
        print(f'encoder payload: {len(copied)} copies, {sum(copied)} bytes; '
              f'{len(allocated)} allocations, {sum(allocated)} requested bytes', flush=True)
        # Two data chunks, not the intervening hole or the 37-byte trailing hole.
        assert copied == [chunk] * 2, ('encoder payload copies changed', cost_rows)
        # The encoded length is 44 header bytes plus the 128 KiB payload.
        assert allocated == [chunk + 44] * 2, ('encoder payload allocations changed', cost_rows)
    if refused:
        case.mount('retry')
        src = os.open(m / 'source', os.O_RDONLY)
        try:
            dst = os.open(m / 'dst', os.O_RDWR)
            try:
                assert os.copy_file_range(src, dst, total) == total
                os.fsync(dst)
                case.cut()
            finally:
                close_after_owner_check(case, dst)
        finally:
            close_after_owner_check(case, src)
        case.unmount()
        case.mount('retry-readonly', readonly=True)
        check_image(m, identities, {'source': content, 'dst': content})
        case.close()
        print('copy retry after fresh import retained exact sparse data: PASS', flush=True)


chunk = 128 * 1024
for label, fault in [('fault', True), ('success', False)]:
    case = Mirror(work / label)
    try:
        run(case, fault)
    finally:
        case.cleanup()
print('MOUNTED-BOUNDED-COPY-SEAL-PASS')
