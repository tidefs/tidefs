#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Match cold FUSE reads before, during, and after one reserved-byte fault."""

import argparse
import errno
import hashlib
import os
from pathlib import Path
import struct
import subprocess as sp
import tempfile
import time


MARKER = b'tidefs-ordinary-record-padding-damage-target:'
DATA = MARKER + hashlib.shake_256(MARKER).digest((128 << 10) - len(MARKER))
GUARD = b'independent committed file'


def padding_offset(loop, byte):
    with open(loop, 'rb', buffering=0) as member:
        raw = member.read()
    at = raw.find(MARKER)
    assert at >= 96 and raw.find(MARKER, at + len(MARKER)) == -1, 'ambiguous target frame'
    header = at - 96 - 44  # uncompressed VFSCHNK1 prefix before the file bytes
    assert raw[header:header + 8] == b'VLOSREC1'
    assert struct.unpack_from('<H', raw, header + 8)[0] == 3
    assert raw[header + 96:header + 104] == b'VFSCHNK1'
    size = struct.unpack_from('<Q', raw, header + 24)[0]
    assert size == len(DATA) + 44 and raw[at:at + len(DATA)] == DATA
    trailer = header + 96 + size + 16
    assert raw[trailer - 16:trailer - 8] == b'VLOSEND2'
    assert raw[trailer:trailer + 8] == b'VLOSINT4'
    assert struct.unpack_from('<H', raw, trailer + 12)[0] == 112
    assert raw[trailer + 80:trailer + 112] == bytes(32)
    return trailer + byte


def sync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def set_byte(loop, at, before, after):
    fd = os.open(loop, os.O_RDWR | os.O_SYNC)
    try:
        assert os.pread(fd, 1, at) == before
        assert os.pwrite(fd, after, at) == 1
        os.fsync(fd)
        assert os.pread(fd, 1, at) == after
    finally:
        os.close(fd)


def member_hash(loop):
    with open(loop, 'rb', buffering=0) as member:
        return hashlib.file_digest(member, 'sha256').hexdigest()


def test(cli, scratch, profile, expected, byte):
    case = Path(tempfile.mkdtemp(prefix=f'trailer-{profile}-', dir=scratch))
    mount = case / 'mnt'
    mount.mkdir()
    image = case / 'member.img'
    with image.open('xb') as f:
        f.truncate(64 << 20)
    env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
    pool = 'pad' + os.urandom(5).hex()
    owner = loop = None

    def ctl(*args):
        sp.run([cli, *args], env=env, check=True, timeout=30)

    def mounted():
        return sp.run(['mountpoint', '-q', mount], timeout=5).returncode == 0

    def start(phase, readonly=False):
        nonlocal owner
        with (case / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mount,
                              '--coherency', profile, '--devices', loop,
                              *(['--read-only'] if readonly else [])], env=env,
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 15
        while time.monotonic() < until:
            if owner.poll() is not None:
                return False
            if mounted():
                fstype, opts = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE,OPTIONS'],
                                               text=True, timeout=5).split()
                assert fstype == 'fuse' and ('ro' if readonly else 'rw') in opts.split(',')
                return True
            time.sleep(.05)
        raise AssertionError(('timed out waiting for FUSE import', phase))

    def export():
        nonlocal owner
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted()
        owner = None

    print('fixture:', case, flush=True)
    guard, target = mount / 'guard', mount / 'target'
    try:
        loop = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=10).strip()
        sp.run(['udevadm', 'settle'], check=True, timeout=20)
        ctl('pool', 'create', pool, '--no-mount', '--zero', '--devices', loop)
        assert start('seed')
        guard.write_bytes(GUARD)
        target.write_bytes(DATA)
        for path in (guard, target, mount):
            sync(path)
        export()
        original = member_hash(loop)
        assert start('clean', readonly=True)
        assert target.read_bytes() == DATA and guard.read_bytes() == GUARD
        export()
        assert member_hash(loop) == original, 'clean read-only import changed the member'
        at = padding_offset(loop, byte)
        set_byte(loop, at, b'\x00', b'\x01')
        damaged = member_hash(loop)
        assert original != damaged
        if start('damaged', readonly=True):
            assert guard.read_bytes() == GUARD
            try:
                assert target.read_bytes() == DATA
            except OSError as error:
                assert error.errno == errno.EIO, error
                observed = 'refused'
            else:
                observed = 'accepted'
            export()
        else:
            log = (case / 'damaged.log').read_text()
            # Pool placement can report a bad selected body as an unreadable
            # target instead of propagating its member-level error message.
            assert ('production integrity trailer padding is not zero' in log
                    or 'strict read could not read every replicated placement target' in log), log
            observed = 'refused'
            owner = None
        assert member_hash(loop) == damaged, 'damaged read-only import changed the member'
        set_byte(loop, at, b'\x01', b'\x00')
        assert member_hash(loop) == original, 'restoration changed unrelated bytes'
        assert start('restored', readonly=True)
        assert target.read_bytes() == DATA and guard.read_bytes() == GUARD
        export()
        assert member_hash(loop) == original, 'restored read-only import changed the member'
        assert observed == expected, (observed, expected)
        print('TRAILER-PADDING-COLD-PASS', profile, observed, at, original, damaged, flush=True)
    finally:
        if owner is not None:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=10)
            if mounted():
                sp.run(['fusermount3', '-uz', mount], check=True, timeout=10)
        if loop is not None:
            sp.run(['losetup', '-d', loop], check=True, timeout=10)
        image.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    parser.add_argument('--expect', choices=('refused', 'accepted'), default='refused')
    parser.add_argument('--byte', type=int, choices=range(80, 112), default=80,
                        metavar='80..111', help='reserved trailer byte to change (default 80)')
    args = parser.parse_args()
    test(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True),
         args.profile, args.expect, args.byte)


if __name__ == '__main__':
    main()
